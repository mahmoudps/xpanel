//! Edge & web configuration renderers: NGINX main/vhosts/WAF/ModSecurity/autoconfig/default-site
//! and shared site-grouping, TLS selection, and edge-isolation verification.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;
use xpanel_core::{
    Account, AccountStatus, DomainKind, ErrorCode, Limit, OsFamily, Result, SiteType, XpanelError,
};

use crate::RenderedFile;
use crate::account_logs;
use crate::crypto::sha256_hex;
use crate::mail::MailTls;
use crate::time_util::{now_epoch_millis, parse_iso_millis};
use crate::types::{
    AccountEdgePolicyExt, AccountRenderExt, Certificate, ConfigTest, DefaultSitePolicy,
    DefaultSiteResponse, Domain, EdgeExtras, HostAction, HostHeaderMode, ModsecurityRuleEngine,
    ModsecuritySettings, NginxHttp2Style, NginxWorkers, ProxyOptions, RatePer, RuleException,
    ServerSettings, SiteOptions, SiteResponses, SiteRules, WafGlobalPolicy, WafSitePolicy,
    XpanelOsProfile,
};
use crate::validate::{
    MANAGEMENT_BACKEND_PORTS, MANAGEMENT_PUBLIC_PORTS, NOFILE_MAX, Upstream, UpstreamAddressClass,
    UpstreamHostKind, assert_account, assert_backend_port, assert_domain_belongs,
    assert_domain_name, assert_id, assert_include_glob, assert_proxy_options, assert_redirect_url,
    assert_regex, assert_safe_abs_path, assert_site_options, assert_site_responses,
    assert_site_upstream, assert_system_user, assert_web_directives, cidr_contains, classify_ip,
    format_cidr, include_lines, invalid, is_domain_name, is_proxy_rule_path, nginx_quote,
    nginx_regex_quote, normalize_hostname, of_site, page_text_escape, parse_cidr_strict, parse_ip,
    parse_upstream, reserved_loopback_ports,
};

pub const XP_ACME_DIR: &str = "/var/lib/xpanel/acme";
pub const XP_NGINX_CACHE_DIR: &str = "/var/cache/xpanel/nginx";
/// Server-wide nginx logs; each account's site logs are in `crate::account_logs`.
pub const XP_NGINX_LOG_DIR: &str = "/var/log/xpanel/nginx";
/// The http-level access log: every server without its own, the management listeners included.
pub const NGINX_PANEL_ACCESS_LOG: &str = "/var/log/xpanel/nginx/access.log";
/// The default server's access log: requests for host names no account has bound.
pub const NGINX_DEFAULT_ACCESS_LOG: &str = "/var/log/xpanel/nginx/default.access.log";
pub const NGINX_ERROR_LOG: &str = "/var/log/xpanel/nginx/error.log";
/// What nginx itself refused on the sites; the agent counts and empties it every minute.
pub const NGINX_REFUSED_LOG: &str = "/var/log/xpanel/nginx/refused.log";
pub const XP_APACHE_LOG_DIR: &str = "/var/log/xpanel/apache";
pub const XP_SSL_DIR: &str = "/etc/xpanel/ssl";
pub const XP_SUSPENDED_DIR: &str = "/usr/share/xpanel/suspended";
/// The page of an account a live transfer is moving away, among the pages of suspended ones.
pub const MOVING_PAGE_SCOPE: &str = "moving";
pub const XP_DEFAULT_SITE_DIR: &str = "/usr/share/xpanel/default";

pub const DEFAULT_TLS_CERT: &str = "/etc/xpanel/ssl/default/fullchain.pem";
pub const DEFAULT_TLS_KEY: &str = "/etc/xpanel/ssl/default/privkey.pem";

pub const MODSEC_MAIN_PATH: &str = "/etc/xpanel/modsecurity/main.conf";
/// The OWASP rules the panel brings, with the lists they read.
pub const OWASP_DIR: &str = "/etc/nginx/xpanel-owasp";
pub const MODSEC_CUSTOM_RULES_PATH: &str = "/etc/xpanel/modsecurity/custom-rules.conf";
pub const MODSEC_VENDOR_DIR: &str = "/etc/xpanel/modsecurity/vendors";
pub const MODSEC_AUDIT_LOG: &str = "/var/log/xpanel/nginx/modsec_audit.log";

pub const BANDWIDTH_LIMIT_PAGE: &str = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><title>Bandwidth limit exceeded</title></head><body><h1>Bandwidth limit exceeded</h1><p>This website has used its monthly bandwidth. It will be available again at the start of next month (UTC) or when the hosting administrator raises the limit.</p></body></html>";

pub const ACCOUNT_PROBE_ROUTE: &str = "/.well-known/xpanel-provisioning";
pub const ACCOUNT_PROBE_HOLD_SECONDS: u32 = 45;
pub const ACCOUNT_PROBE_ASSET_DIR: &str = "/etc/xpanel/account-probe";
pub const ACCOUNT_PROBE_ASSET: &str = "/etc/xpanel/account-probe/probe.php";
pub const ACCOUNT_PROBE_RUNTIME: &str = "/run/xpanel-account-probe";

pub const ACCOUNT_PAGE_ALIAS: &str = "/.xpanel-page";

pub fn cert_paths(cert_id: &str) -> Result<(String, String)> {
    let id = assert_id(cert_id, "certificate id")?;
    Ok((
        format!("{XP_SSL_DIR}/{id}/fullchain.pem"),
        format!("{XP_SSL_DIR}/{id}/privkey.pem"),
    ))
}

/// Whether nginx, Dovecot and Postfix can start with the two files of a certificate: each is there
/// and holds whole PEM blocks of its kind. A crash can leave a file empty or cut short.
pub fn pair_intact(cert_file: &str, key_file: &str) -> bool {
    let holds = |file: &str, kind: &str| {
        std::fs::read_to_string(file).is_ok_and(|text| pem_intact(&text, kind))
    };
    holds(cert_file, "CERTIFICATE") && holds(key_file, "PRIVATE KEY")
}

fn pem_intact(text: &str, kind: &str) -> bool {
    let label = |block: &str| {
        let (label, rest) = block.split_once("-----")?;
        let (body, _) = rest.split_once(&format!("-----END {label}-----"))?;
        let body: String = body.split_whitespace().collect();
        let der = crate::crypto::base64_decode(&body)?;
        (!der.is_empty()).then(|| label.ends_with(kind))
    };
    let blocks: Option<Vec<bool>> = text.split("-----BEGIN ").skip(1).map(label).collect();
    blocks.is_some_and(|kinds| kinds.contains(&true))
}

pub fn nginx_module_includes(os: &XpanelOsProfile) -> Vec<String> {
    if os.family == OsFamily::Rhel {
        vec!["/usr/share/nginx/modules/*.conf".to_string()]
    } else {
        vec![format!("{}/modules-enabled/*.conf", os.paths.nginx_root)]
    }
}

pub fn system_php_lib_dir(os: &XpanelOsProfile) -> &'static str {
    if os.family == OsFamily::Rhel {
        "/usr/share/pear"
    } else {
        "/usr/share/php"
    }
}

pub fn indent_lines(lines: &[String], n: usize) -> Vec<String> {
    let pad = "    ".repeat(n);
    lines
        .iter()
        .map(|l| {
            if l.is_empty() {
                l.clone()
            } else {
                format!("{pad}{l}")
            }
        })
        .collect()
}

pub fn nginx_block(head: &str, body: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(body.len() + 2);
    out.push(format!("{head} {{"));
    out.extend(indent_lines(body, 1));
    out.push("}".to_string());
    out
}

// ---- Site grouping & TLS selection --------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct SiteGroup {
    pub main: Domain,
    pub aliases: Vec<Domain>,
    pub names: Vec<String>,
    pub wildcards: Vec<String>,
    pub owners: BTreeMap<String, Domain>,
}

fn www_of(name: &str) -> Option<String> {
    if name.starts_with("www.") {
        return None;
    }
    let w = format!("www.{name}");
    if is_domain_name(&w) { Some(w) } else { None }
}

/// A configured name owns its www address unless that name has a site of its own.
pub fn domain_names(name: &str, declared: &BTreeSet<String>) -> Vec<String> {
    match www_of(name) {
        Some(w) if !declared.contains(&w) => vec![name.to_owned(), w],
        _ => vec![name.to_owned()],
    }
}

fn names_for(d: &Domain, declared: &BTreeSet<String>) -> (Vec<String>, Vec<String>) {
    let names = domain_names(&d.name, declared);
    let wildcards = if d.wildcard {
        vec![format!("*.{}", d.name)]
    } else {
        Vec::new()
    };
    (names, wildcards)
}

pub fn group_sites(account: &Account, domains: &[Domain]) -> Result<Vec<SiteGroup>> {
    group_sites_at(account, domains, now_epoch_millis())
}

fn group_sites_at(account: &Account, domains: &[Domain], now: i64) -> Result<Vec<SiteGroup>> {
    let joins_parent = |d: &Domain| {
        d.kind == DomainKind::Alias && d.redirect.is_none() && !d.suspended && !expired(d, now)
    };
    assert_account(account)?;
    for d in domains {
        assert_domain_belongs(account, d).map_err(|e| of_site(&d.name, e))?;
    }
    let mut by_id = BTreeMap::new();
    for d in domains {
        if by_id.contains_key(&d.id) {
            return Err(invalid("domain id", &d.id, "is duplicated"));
        }
        by_id.insert(d.id.clone(), d);
    }
    let declared: BTreeSet<String> = domains.iter().map(|d| d.name.clone()).collect();
    let primary = domains
        .iter()
        .find(|d| d.kind == DomainKind::Primary)
        .or_else(|| domains.iter().find(|d| d.name == account.primary_domain));

    let mut order: Vec<String> = Vec::new();
    let mut groups: BTreeMap<String, SiteGroup> = BTreeMap::new();
    for d in domains {
        if joins_parent(d) {
            continue;
        }
        let (names, wildcards) = names_for(d, &declared);
        let mut owners = BTreeMap::new();
        for n in names.iter().chain(wildcards.iter()) {
            owners.insert(n.clone(), d.clone());
        }
        order.push(d.id.clone());
        groups.insert(
            d.id.clone(),
            SiteGroup {
                main: d.clone(),
                aliases: Vec::new(),
                names,
                wildcards,
                owners,
            },
        );
    }
    for d in domains {
        if !joins_parent(d) {
            continue;
        }
        let parent = match &d.parent_id {
            Some(pid) => by_id.get(pid).copied(),
            None => primary,
        }
        .ok_or_else(|| {
            invalid(
                "alias domain",
                &d.name,
                "has no parent domain in this account",
            )
        })?;
        let g = groups.get_mut(&parent.id).ok_or_else(|| {
            invalid(
                "alias domain",
                &d.name,
                &format!("parent {} is itself an alias", parent.name),
            )
        })?;
        let (names, wildcards) = names_for(d, &declared);
        g.aliases.push(d.clone());
        for n in names.iter().chain(wildcards.iter()) {
            g.owners.insert(n.clone(), d.clone());
        }
        g.names.extend(names);
        g.wildcards.extend(wildcards);
    }

    let mut seen = BTreeSet::new();
    let mut result = Vec::with_capacity(order.len());
    for id in order {
        let g = groups.remove(&id).unwrap();
        for n in g.names.iter().chain(g.wildcards.iter()) {
            if !seen.insert(n.clone()) {
                return Err(invalid("server name", n, "is used by more than one site"));
            }
        }
        result.push(g);
    }
    Ok(result)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SiteMode {
    Suspended,
    Redirect,
    Backend,
    Upstream,
}

fn expired(d: &Domain, now: i64) -> bool {
    d.expires_at
        .as_deref()
        .is_some_and(|exp| !matches!(parse_iso_millis(exp), Some(at) if at > now))
}

pub fn is_site_suspended(account: &Account, d: &Domain, now_ms: Option<i64>) -> bool {
    account.status != AccountStatus::Active
        || d.suspended
        || expired(d, now_ms.unwrap_or_else(now_epoch_millis))
}

pub fn site_mode(account: &Account, d: &Domain, now_ms: Option<i64>) -> SiteMode {
    if is_site_suspended(account, d, now_ms) {
        return SiteMode::Suspended;
    }
    if d.redirect.is_some() {
        return SiteMode::Redirect;
    }
    match d.site_type {
        SiteType::Php | SiteType::Static => SiteMode::Backend,
        SiteType::Proxy | SiteType::Node | SiteType::Python => SiteMode::Upstream,
    }
}

fn site_upstream(d: &Domain, settings: &ServerSettings) -> Result<Upstream> {
    let raw = d.upstream.as_deref().unwrap_or("");
    let reserved = reserved_loopback_ports([
        settings.backend_port,
        settings.backend_tls_port,
        settings.panel_port,
        settings.ssh_port,
    ]);
    assert_site_upstream(d.site_type, raw, &reserved)
}

pub fn cert_covers(cert: &Certificate, host: &str) -> bool {
    names_cover(&cert.names, host)
}

/// Whether one of a certificate's names, one `*.` label included, covers `host`.
pub fn names_cover(names: &[String], host: &str) -> bool {
    let host_l = host.to_ascii_lowercase();
    names.iter().any(|pattern| {
        let p = pattern.to_ascii_lowercase();
        if p == host_l {
            return true;
        }
        let Some(rest_p) = p.strip_prefix("*.") else {
            return false;
        };
        if let Some(dot) = host_l.find('.') {
            dot > 0 && &host_l[dot + 1..] == rest_p
        } else {
            false
        }
    })
}

pub fn cert_for_name<'a>(
    host: &str,
    owner: &Domain,
    main: &Domain,
    certs: &'a [Certificate],
) -> Option<&'a Certificate> {
    for id_opt in [&owner.certificate_id, &main.certificate_id] {
        if let Some(id) = id_opt
            && let Some(c) = certs.iter().find(|x| &x.id == id)
            && cert_covers(c, host)
        {
            return Some(c);
        }
    }
    certs.iter().find(|c| cert_covers(c, host))
}

pub fn resolve_domain_effective_ips(
    domain: &Domain,
    account: &Account,
) -> (String, Option<String>) {
    let v4 = domain.ipv4.as_deref().unwrap_or(&account.ipv4).to_string();
    let v6 = domain.ipv6.clone().or_else(|| account.ipv6.clone());
    (v4, v6)
}

// ---- Trusted proxies ----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrustedProxyPolicy {
    pub cidrs: Vec<String>,
    pub header: String,
}

impl Default for TrustedProxyPolicy {
    fn default() -> Self {
        Self {
            cidrs: Vec::new(),
            header: "X-Forwarded-For".to_string(),
        }
    }
}

/// The policy as nginx renders it: each public network once, a single address without its `/32`
/// or `/128`.
pub fn parse_trusted_proxy_policy(
    policy: &TrustedProxyPolicy,
    local_addresses: &[String],
) -> Result<TrustedProxyPolicy> {
    if policy.header != "X-Forwarded-For" || policy.cidrs.len() > 32 {
        return Err(XpanelError::new(
            ErrorCode::Validation,
            "exactly cidrs (at most 32) and header X-Forwarded-For are required",
        ));
    }
    const FORBIDDEN_NETS: &[&str] = &[
        "0.0.0.0/8",
        "10.0.0.0/8",
        "100.64.0.0/10",
        "127.0.0.0/8",
        "169.254.0.0/16",
        "172.16.0.0/12",
        "192.168.0.0/16",
        "224.0.0.0/4",
        "240.0.0.0/4",
        "::/128",
        "::1/128",
        "64:ff9b::/96",
        "100::/64",
        "fc00::/7",
        "fe80::/10",
        "ff00::/8",
    ];
    let global_v6 = parse_cidr_strict("2000::/3", "trusted proxy")?;
    let mut nets = Vec::with_capacity(policy.cidrs.len());
    for raw in &policy.cidrs {
        let parsed = parse_cidr_strict(raw, "trusted proxy")?;
        let too_broad = match parsed.version {
            // Networks as large as the ones Cloudflare publishes pass.
            crate::validate::IpVersion::V4 => parsed.prefix < 10,
            crate::validate::IpVersion::V6 => {
                parsed.prefix < 24 || !cidr_contains(global_v6, parsed.ip())
            }
        };
        let overlaps_forbidden = FORBIDDEN_NETS.iter().any(|f| {
            let fn_ = parse_cidr_strict(f, "forbidden").unwrap();
            fn_.version == parsed.version
                && (cidr_contains(fn_, parsed.ip()) || cidr_contains(parsed, fn_.ip()))
        });
        if too_broad || overlaps_forbidden {
            return Err(XpanelError::new(
                ErrorCode::Validation,
                "local, private, shared, multicast and overly broad networks cannot be trusted",
            ));
        }
        nets.push(parsed);
    }
    for local_raw in local_addresses {
        let local = parse_ip(local_raw).ok_or_else(|| {
            XpanelError::new(
                ErrorCode::PreconditionFailed,
                "local interface inventory could not be verified",
            )
        })?;
        if nets.iter().any(|n| cidr_contains(*n, local)) {
            return Err(XpanelError::new(
                ErrorCode::Validation,
                "a trusted proxy range cannot include a local interface",
            ));
        }
    }
    for i in 0..nets.len() {
        for j in 0..i {
            if nets[i].version == nets[j].version
                && (cidr_contains(nets[i], nets[j].ip()) || cidr_contains(nets[j], nets[i].ip()))
            {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "trusted proxy ranges must be distinct and non-overlapping",
                ));
            }
        }
    }
    let mut cidrs: Vec<String> = nets.into_iter().map(format_cidr).collect();
    cidrs.sort();
    Ok(TrustedProxyPolicy {
        cidrs,
        header: "X-Forwarded-For".to_string(),
    })
}

pub fn render_trusted_proxy_real_ip(policy: &TrustedProxyPolicy) -> Result<String> {
    let checked = parse_trusted_proxy_policy(policy, &[])?;
    if checked.cidrs.is_empty() {
        Ok("# real client IP: TCP peer (no trusted proxies configured)\n".to_string())
    } else {
        let mut lines: Vec<String> = checked
            .cidrs
            .iter()
            .map(|c| format!("set_real_ip_from {c};"))
            .collect();
        lines.push("real_ip_header X-Forwarded-For;".to_string());
        lines.push("real_ip_recursive off;".to_string());
        lines.push(String::new());
        Ok(lines.join("\n"))
    }
}

// ---- Panel TLS policy -------------------------------------------------------------------------

/// First line of every management nginx file the TLS lifecycle accepts as xPanel's own.
pub const MANAGEMENT_MANAGED_MARKER: &str = "# Managed by xPanel management TLS lifecycle v1.\n";
/// The TLS policy every management listener (`:2083`, `:2087`, `:2096`) includes.
pub const MANAGEMENT_TLS_POLICY_PATH: &str = "/etc/nginx/xpanel-management/tls-policy.conf";

/// cPanel Web Services Configuration: the protocols and OpenSSL cipher list of the panel
/// listeners.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PanelTlsPolicy {
    pub protocols: Vec<String>,
    pub ciphers: String,
}

impl Default for PanelTlsPolicy {
    fn default() -> Self {
        Self {
            protocols: vec!["TLSv1.2".to_string(), "TLSv1.3".to_string()],
            ciphers: "HIGH:!aNULL:!MD5".to_string(),
        }
    }
}

/// Distinct protocols from TLSv1.2 and TLSv1.3 in that order, and a cipher list of OpenSSL
/// tokens only, so the value never ends the nginx directive.
pub fn validate_panel_tls_policy(p: &PanelTlsPolicy) -> Result<PanelTlsPolicy> {
    const KNOWN: [&str; 2] = ["TLSv1.2", "TLSv1.3"];
    let distinct: BTreeSet<&str> = p.protocols.iter().map(String::as_str).collect();
    if p.protocols.is_empty()
        || distinct.len() != p.protocols.len()
        || distinct.iter().any(|v| !KNOWN.contains(v))
    {
        return Err(invalid(
            "panel TLS protocols",
            &p.protocols.join(","),
            "must be distinct values from TLSv1.2 and TLSv1.3",
        ));
    }
    if p.ciphers.is_empty()
        || p.ciphers.len() > 1024
        || !p
            .ciphers
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b":+!@=_-".contains(&b))
    {
        return Err(invalid(
            "panel TLS ciphers",
            &p.ciphers,
            "must be an OpenSSL cipher list",
        ));
    }
    Ok(PanelTlsPolicy {
        protocols: KNOWN
            .iter()
            .filter(|v| distinct.contains(*v))
            .map(|v| (*v).to_string())
            .collect(),
        ciphers: p.ciphers.clone(),
    })
}

/// The management `tls-policy.conf` the TLS lifecycle keeps once xPanel wrote it.
pub fn render_panel_tls_policy(p: &PanelTlsPolicy) -> Result<String> {
    let checked = validate_panel_tls_policy(p)?;
    Ok(format!(
        "{MANAGEMENT_MANAGED_MARKER}ssl_protocols {};\nssl_ciphers {};\n",
        checked.protocols.join(" "),
        checked.ciphers
    ))
}

// ---- WAF & ModSecurity --------------------------------------------------------------------------

pub fn site_zone_id(site_name: &str) -> String {
    sha256_hex(site_name.as_bytes())[..12].to_string()
}

/// The lines of a rule text that say something, each with whether it continues the one before it.
/// A continued line is never a comment: the engine joins it to the line before it.
fn modsec_rule_lines(text: &str) -> Vec<(bool, &str)> {
    let mut lines = Vec::new();
    let mut continued = false;
    for line in text.split('\n').map(str::trim_end) {
        let said = line.trim_start();
        if !continued && (said.is_empty() || said.starts_with('#')) {
            continue;
        }
        lines.push((continued, line));
        continued = line.ends_with('\\');
    }
    lines
}

/// The rule text as the engine gets it, without its comments. A comment loads nothing, so a rule set
/// may name any directive there. Yet inside an open quotation the engine reads a `#` line as a part
/// of the rule, so what was not checked is not written either.
pub fn modsec_rule_text(text: &str) -> String {
    let lines = modsec_rule_lines(text).into_iter();
    lines.map(|(_, line)| format!("{line}\n")).collect()
}

pub fn modsec_rule_problem(text: &str) -> Option<&'static str> {
    if text
        .replace("\r\n", "\n")
        .chars()
        .any(|c| matches!(c, '\u{0000}'..='\u{0008}' | '\u{000b}'..='\u{001f}' | '\u{007f}'))
    {
        return Some("control_characters");
    }
    static FORBIDDEN_RE: OnceLock<Regex> = OnceLock::new();
    let fre = FORBIDDEN_RE.get_or_init(|| {
        Regex::new(r"(?im)\bexec:|@inspectFile\b|\bSec(?:RuleScript|RemoteRules\w*|AuditLog\w*|DebugLog\w*|DataDir|TmpDir|UploadDir|GeoLookupDb|GsbLookupDb|Unicode\w*|ChrootDir|Guardian\w*)\b|^\s*Include\b").unwrap()
    });
    let lines = modsec_rule_lines(text);
    let mut joined = String::new();
    for line in lines.iter().map(|(_, line)| line.trim_start()) {
        match line.strip_suffix('\\') {
            Some(start) => joined.push_str(start),
            None => joined.extend([line, "\n"]),
        }
    }
    if fre.is_match(&joined) || lines.iter().any(|(_, line)| fre.is_match(line)) {
        return Some("forbidden_directive");
    }
    static DIR_RE: OnceLock<Regex> = OnceLock::new();
    let dre = DIR_RE.get_or_init(|| {
        Regex::new(r"^Sec(?:Rule|Action|Marker|ComponentSignature|DefaultAction|CollectionTimeout|RuleRemoveBy(?:Id|Tag|Msg)|RuleUpdate(?:ActionById|TargetBy(?:Id|Tag|Msg)))(?:\s|$)").unwrap()
    });
    lines
        .iter()
        .any(|(continued, line)| !continued && !dre.is_match(line.trim_start()))
        .then_some("unsupported_directive")
}

pub fn modsec_rule_ids(text: &str) -> Vec<u32> {
    static ID_RE: OnceLock<Regex> = OnceLock::new();
    let re = ID_RE.get_or_init(|| Regex::new(r"\bid:'?(\d{1,9})").unwrap());
    re.captures_iter(text)
        .filter_map(|c| c[1].parse::<u32>().ok())
        .collect()
}

fn safe_rule_file(name: &str) -> Result<&str> {
    static RE: OnceLock<Regex> = OnceLock::new();
    if RE
        .get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$").unwrap())
        .is_match(name)
    {
        Ok(name)
    } else {
        Err(invalid(
            "ModSecurity rule file",
            name,
            "must be one file name",
        ))
    }
}

fn unique_cidrs(what: &str, v: &[String]) -> Result<Vec<String>> {
    if v.len() > 5000 {
        return Err(invalid(
            what,
            &v.len().to_string(),
            "more than 5000 entries",
        ));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in v {
        let formatted = format_cidr(parse_cidr_strict(item, what)?);
        if seen.insert(formatted.clone()) {
            out.push(formatted);
        }
    }
    Ok(out)
}

fn unique_regexes(what: &str, v: &[String]) -> Result<Vec<String>> {
    if v.len() > 5000 {
        return Err(invalid(
            what,
            &v.len().to_string(),
            "more than 5000 entries",
        ));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in v {
        let r = assert_regex(item, what)?;
        if seen.insert(r.to_string()) {
            out.push(r.to_string());
        }
    }
    Ok(out)
}

pub fn render_waf_http(
    policy: Option<&WafGlobalPolicy>,
    modsec: Option<&ModsecuritySettings>,
) -> Result<String> {
    let default_p = WafGlobalPolicy::default();
    let p = policy.unwrap_or(&default_p);
    let trusted = unique_cidrs("trusted IP", &p.trusted_ips)?;
    let ips = unique_cidrs("denied IP", &p.deny_ips)?;
    let uas = unique_regexes("denied user agent", &p.deny_user_agents)?;
    let paths = unique_regexes("denied path", &p.deny_paths)?;

    let mut lines = vec![
        "# xPanel WAF: server-wide lists".to_string(),
        "limit_req_status 429;".to_string(),
        "limit_conn_status 429;".to_string(),
        "limit_req_zone $binary_remote_addr zone=xpanel_site_sign_in:1m rate=1r/s;".to_string(),
    ];
    let mut trusted_body = vec!["default 0;".to_string()];
    trusted_body.extend(trusted.iter().map(|ip| format!("{ip} 1;")));
    lines.extend(nginx_block("geo $xpanel_waf_trusted", &trusted_body));
    // An IPv6 network gives one customer a /64, so its first four groups are one visitor. nginx
    // writes them out or shortens a run of zeros to `::`.
    lines.extend(nginx_block(
        "map \"$xpanel_waf_trusted $remote_addr\" $xpanel_waf_key",
        &[
            "~^1 \"\";".to_string(),
            "\"~^0 (?<xpanel_net>(?:[0-9a-f]+:){1,3}:)\" $xpanel_net;".to_string(),
            "\"~^0 (?<xpanel_net>(?:[0-9a-f]+:){4})\" $xpanel_net;".to_string(),
            "default $binary_remote_addr;".to_string(),
        ],
    ));
    // The name of a visitor's file in HELD_DIR, as `visitor_key` makes it.
    lines.extend(nginx_block(
        "map $remote_addr $xpanel_visitor",
        &[
            "\"~^(?<xpanel_net>(?:[0-9a-f]+:){1,3}:)\" $xpanel_net;".to_string(),
            "\"~^(?<xpanel_net>(?:[0-9a-f]+:){4})\" $xpanel_net;".to_string(),
            "default $remote_addr;".to_string(),
        ],
    ));
    // Why a site refuses a request for a reason of its own; the site sets it.
    lines.extend(nginx_block(
        "map \"\" $xpanel_refusal",
        &["default \"\";".to_string()],
    ));
    if !p.fronts.is_empty() {
        lines.push(format!("include {FRONTS_HTTP};"));
    }
    if let Some(rate) = p.sign_in_per_minute {
        lines.extend(nginx_block(
            "map \"$request_method $uri\" $xpanel_sign_in_key",
            &[
                format!("\"~*^POST /(?:.+/)?(?:{SIGN_IN_PAGES})/?$\" $xpanel_waf_key;"),
                "default \"\";".to_string(),
            ],
        ));
        lines.push(format!(
            "limit_req_zone $xpanel_sign_in_key zone=xpanel_sign_in:4m rate={rate}r/m;"
        ));
    }
    if p.close_slow {
        lines.extend([
            "client_header_timeout 20s;".to_string(),
            "client_body_timeout 30s;".to_string(),
            "send_timeout 30s;".to_string(),
            "reset_timedout_connection on;".to_string(),
        ]);
    }
    if p.check_visitors {
        lines.push(format!("include {VISITOR_CHECK_HTTP};"));
    }
    let mut deny_ip_body = vec!["default 0;".to_string()];
    deny_ip_body.extend(ips.iter().map(|ip| format!("{ip} 1;")));
    lines.extend(nginx_block("geo $xpanel_waf_deny_ip", &deny_ip_body));

    let mut deny_ua_body = vec!["default 0;".to_string()];
    for r in &uas {
        deny_ua_body.push(format!(
            "{} 1;",
            nginx_regex_quote(&format!("~*{r}"), "nginx pattern")?
        ));
    }
    lines.extend(nginx_block(
        "map $http_user_agent $xpanel_waf_deny_ua",
        &deny_ua_body,
    ));

    // A crawler reads `robots.txt` first, and takes a refusal of it for leave to read everything
    // (RFC 9309, 2.3.1.3). So that one address answers it, and says no.
    lines.extend(nginx_block(
        "map $http_user_agent $xpanel_ai_crawler",
        &[
            "default 0;".to_string(),
            format!(
                "{} 1;",
                nginx_regex_quote(&crate::ai_crawlers::pattern(), "nginx pattern")?
            ),
        ],
    ));
    lines.extend(nginx_block(
        "map \"$xpanel_ai_crawler $uri\" $xpanel_crawler_asks",
        &[
            "default \"\";".to_string(),
            "\"1 /robots.txt\" robots;".to_string(),
            "\"~^1 \" page;".to_string(),
        ],
    ));

    let mut deny_path_body = vec!["default 0;".to_string()];
    for r in &paths {
        deny_path_body.push(format!(
            "{} 1;",
            nginx_regex_quote(&format!("~{r}"), "nginx pattern")?
        ));
    }
    lines.extend(nginx_block(
        "map $uri $xpanel_waf_deny_path",
        &deny_path_body,
    ));

    // Why nginx refused a request on its own; empty for an answer that came from the site.
    lines.extend(nginx_block(
        "map \"$status $upstream_status $xpanel_waf_deny_ip$xpanel_waf_deny_ua$xpanel_waf_deny_path$xpanel_refusal $uri\" $xpanel_refused",
        &[
            "default \"\";".to_string(),
            "\"~^4(?:03|44)  000(?<xpanel_reason>held|direct|crawler) \" $xpanel_reason;".to_string(),
            "\"~^4(?:03|44)  [01]*1\" listed;".to_string(),
            "\"~^429  \" speed;".to_string(),
            format!("\"~^503  000 {VISITOR_CHECK_PATH}/page$\" check;"),
        ],
    ));

    if let Some(m) = modsec {
        assert_safe_abs_path(&m.engine_conf, "ModSecurity engine config")?;
        // Each hosted site turns the engine on for itself: the panel's own listeners share this
        // nginx, and their requests (file saves, SQL) must not pass through the rules.
        lines.push(format!("modsecurity_rules_file {MODSEC_MAIN_PATH};"));
    }
    Ok(format!("{}\n", lines.join("\n")))
}

/// One folder for each site with a sensor, and in it an empty file for each visitor held off it:
/// nginx looks for the file, so holding a visitor off reloads nothing.
pub const HELD_DIR: &str = "/etc/nginx/xpanel-held";

/// What one visitor is counted and held by: the address, or the first half of an IPv6 one, which
/// is one customer. `address` is written as nginx writes it.
pub fn visitor_key(address: &str) -> &str {
    let groups: Vec<usize> = address.match_indices(':').map(|(at, _)| at).collect();
    match address.find("::") {
        Some(at) if at > 0 && groups.iter().filter(|g| **g <= at).count() <= 3 => {
            &address[..at + 2]
        }
        _ if groups.len() >= 4 => &address[..=groups[3]],
        _ => address,
    }
}

/// The networks of the delivery service in front of the sites.
pub const FRONTS_HTTP: &str = "/etc/nginx/xpanel-fronts.conf";

/// Takes the visitor's address from what the `fronts` say, and tells who comes through them.
/// `header_set`: the main file already names the header, for the proxies saved there.
pub fn render_fronts(fronts: &[String], header_set: bool) -> Result<RenderedFile> {
    let fronts = unique_cidrs("front network", fronts)?;
    let mut lines = vec!["# Managed by xPanel: the networks in front of the sites".to_string()];
    lines.extend(fronts.iter().map(|net| format!("set_real_ip_from {net};")));
    if !header_set {
        lines.push("real_ip_header X-Forwarded-For;".to_string());
        lines.push("real_ip_recursive off;".to_string());
    }
    let mut through = vec!["default 0;".to_string()];
    // The server asks its own sites too.
    through.extend(["127.0.0.0/8 1;".to_string(), "::1 1;".to_string()]);
    through.extend(fronts.iter().map(|net| format!("{net} 1;")));
    lines.extend(nginx_block(
        "geo $realip_remote_addr $xpanel_through_front",
        &through,
    ));
    Ok(RenderedFile {
        path: FRONTS_HTTP.to_string(),
        content: format!("{}\n", lines.join("\n")),
        mode: 0o644,
    })
}

/// The names of the cookies that hold a sign-in, as the usual site programs give them.
const SIGN_IN_COOKIES: &str = "^(?:__secure-|__host-)?(?:[a-z0-9_.-]*sess(?:ion)?(?:_?id)?|s?sess[0-9a-f]{32}|[a-z0-9_.-]*[._-]sid|sid|wordpress_(?:sec|logged_in)?_?[0-9a-f]{32}|remember_[a-z0-9_]+|rememberme|[0-9a-f]{32})$";

/// Browsers keep a sign-in cookie from the scripts of the page, and every cookie of a site that is
/// always on HTTPS from the plain connection. A name that scripts read to answer a form keeps
/// what the site gave it.
pub fn cookie_guard_lines(always_https: bool) -> Vec<String> {
    let mut lines = Vec::new();
    let secure = if always_https { " secure" } else { "" };
    if always_https {
        lines.push("proxy_cookie_flags \"~(?:csrf|xsrf)\" secure;".to_string());
    }
    lines.push(format!(
        "proxy_cookie_flags \"~{SIGN_IN_COOKIES}\" httponly{secure};"
    ));
    if always_https {
        lines.push("proxy_cookie_flags ~ secure;".to_string());
    }
    lines
}

/// Where the usual site programs take a name and a password.
const SIGN_IN_PAGES: &str = r"wp-login\.php|xmlrpc\.php|administrator/index\.php|admin/index\.php|admin/login(?:\.php)?|user/login|login/index\.php|login(?:\.php)?|signin|sign-in|customer/account/loginPost";

/// The secret and the decision of the visitor check, readable by root alone: the site files are
/// not.
pub const VISITOR_CHECK_HTTP: &str = "/etc/nginx/xpanel-visitor-check.conf";
pub const VISITOR_SIGN_COOKIE: &str = "xpanel_visitor_sign";
pub const VISITOR_UNTIL_COOKIE: &str = "xpanel_visitor_until";
/// The page of the check, `en.html` and `ar.html`.
pub const VISITOR_CHECK_DIR: &str = "/etc/nginx/xpanel-visitor-check";
const VISITOR_CHECK_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; base-uri 'none'";
/// Proves to the panel's programs that a request came through this nginx.
pub const MANAGEMENT_INGRESS_INCLUDE: &str = "/etc/nginx/xpanel-management/ingress-secret.conf";
/// The path on every site that hands out and takes the browser's proof.
pub const VISITOR_CHECK_PATH: &str = "/.well-known/xpanel-visitor";
/// Where the panel's program answers it.
pub const VISITOR_CHECK_ROUTE: &str = "/api/visitor-check";

/// The path on every site with PHP where a person who opened WordPress from the panel is signed in.
pub const SITE_SIGN_IN_PATH: &str = "/.well-known/xpanel-sign-in";
/// Where the panel's program answers it.
pub const SITE_SIGN_IN_ROUTE: &str = "/api/site-sign-in";
/// What its page may do: run its own script and send the link's secret back to the site.
pub const SITE_SIGN_IN_CSP: &str = VISITOR_CHECK_CSP;

/// What the cookies of a visitor who proved a browser hold: the end time, and the signature that
/// [`render_visitor_check`] makes nginx compare.
pub fn visitor_signature(secret: &str, until: i64, address: &str, browser: &[u8]) -> String {
    use base64::Engine as _;
    use md5::Digest as _;
    let mut text = format!("{until} {address} ").into_bytes();
    text.extend_from_slice(browser);
    text.extend_from_slice(format!(" {secret}").as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(md5::Md5::digest(text))
}

/// The http lines of the visitor check. A visitor shows a cookie signed for its address, browser
/// and an end time; what certificates and programs of the server ask for stays open.
pub fn render_visitor_check(secret: &str) -> Result<RenderedFile> {
    if secret.len() != 64 || !secret.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid(
            "visitor secret",
            "(hidden)",
            "must be 64 hex digits",
        ));
    }
    let mut lines = vec![
        "# Managed by xPanel: visitors prove they use a browser".to_string(),
        format!("secure_link $cookie_{VISITOR_SIGN_COOKIE},$cookie_{VISITOR_UNTIL_COOKIE};"),
        format!("secure_link_md5 \"$secure_link_expires $remote_addr $http_user_agent {secret}\";"),
    ];
    lines.extend(nginx_block(
        "map \"$secure_link $xpanel_waf_trusted $uri\" $xpanel_visitor_unknown",
        &[
            // Asked again after the page of the check became the address of the request.
            "volatile;".to_string(),
            "\"~^1 \" 0;".to_string(),
            "\"~^0? 1 \" 0;".to_string(),
            "\"~^0? 0 /\\.well-known/\" 0;".to_string(),
            "default 1;".to_string(),
        ],
    ));
    lines.extend(nginx_block(
        "map $http_accept_language $xpanel_visitor_page",
        &["\"~*^ar\" ar;".to_string(), "default en;".to_string()],
    ));
    lines.extend([
        "limit_req_zone $binary_remote_addr zone=xpanel_visitor:4m rate=2r/s;".to_string(),
        "limit_req_zone $server_protocol zone=xpanel_visitor_all:1m rate=200r/s;".to_string(),
    ]);
    Ok(RenderedFile {
        path: VISITOR_CHECK_HTTP.to_string(),
        content: format!("{}\n", lines.join("\n")),
        mode: 0o600,
    })
}

/// A body the engine read only in part is not a malformed one. The rules it skips then are the
/// "body could not be parsed" checks of the packaged settings and of the OWASP set. It comes first:
/// a rule can only skip rules that load after it.
const LARGE_BODY_RULE: &str = "SecRule INBOUND_DATA_ERROR \"@eq 1\" \"id:430100,phase:2,pass,nolog,\
ctl:ruleRemoveById=200002,ctl:ruleRemoveById=200003,ctl:ruleRemoveById=200004,\
ctl:ruleRemoveById=920130,ctl:ruleRemoveById=920140\"";

pub fn render_modsecurity_main(m: &ModsecuritySettings) -> Result<RenderedFile> {
    assert_safe_abs_path(&m.engine_conf, "ModSecurity engine config")?;
    let mut lines = vec![
        "# Managed by xPanel: ModSecurity rules for Nginx".to_string(),
        LARGE_BODY_RULE.to_string(),
        format!("Include {}", m.engine_conf),
    ];
    let engine = match m.rule_engine {
        ModsecurityRuleEngine::On => "On",
        ModsecurityRuleEngine::DetectionOnly => "DetectionOnly",
    };
    lines.extend([
        format!("SecRuleEngine {engine}"),
        // nginx holds the upload limit. The packaged limit would refuse every larger body; now the
        // engine reads that much of it and lets the rest pass.
        "SecRequestBodyLimitAction ProcessPartial".to_string(),
        // The head of an answer is sent before its body is judged: a rule could only cut the page
        // off, and the visitor would see an empty one.
        "SecResponseBodyAccess Off".to_string(),
        // The packaged setting reports this server to the ModSecurity project.
        "SecStatusEngine Off".to_string(),
        "SecAuditEngine RelevantOnly".to_string(),
        "SecAuditLogType Serial".to_string(),
        "SecAuditLogFormat JSON".to_string(),
        "SecAuditLogParts ABHZ".to_string(),
        format!("SecAuditLog {MODSEC_AUDIT_LOG}"),
    ]);
    // With every file off the setup stays out too: another edition may bring its own.
    if !m.owasp_files.is_empty() {
        lines.push(format!("Include {OWASP_DIR}/crs-setup.conf"));
    }
    for name in &m.owasp_files {
        lines.push(format!("Include {OWASP_DIR}/{}", safe_rule_file(name)?));
    }
    if let Some(vendors) = &m.vendor_files {
        let mut named = "";
        for vf in vendors {
            let v = safe_rule_file(&vf.vendor)?;
            let f = safe_rule_file(&vf.file)?;
            if named != v {
                // An update may change the rules and keep every file name. Only a changed file makes
                // nginx test and load them.
                let digest = vf.archive_sha256.chars().filter(char::is_ascii_hexdigit);
                lines.push(format!("# {v} {}", digest.collect::<String>()));
                named = v;
            }
            lines.push(format!(
                "Include {}",
                assert_include_glob(&format!("{MODSEC_VENDOR_DIR}/{v}/{f}"), "include path")?
            ));
        }
    }
    if m.custom_rules.as_ref().is_some_and(|r| !r.is_empty()) {
        lines.push(format!("Include {MODSEC_CUSTOM_RULES_PATH}"));
    }
    Ok(RenderedFile {
        path: MODSEC_MAIN_PATH.to_string(),
        content: format!("{}\n", lines.join("\n")),
        mode: 0o644,
    })
}

pub fn render_modsecurity_custom_rules(rules: &[String]) -> Result<Option<RenderedFile>> {
    if rules.is_empty() {
        return Ok(None);
    }
    for rule in rules {
        if let Some(problem) = modsec_rule_problem(rule) {
            return Err(invalid("ModSecurity rule", problem, "is not accepted"));
        }
    }
    let rules: String = rules.iter().map(|rule| modsec_rule_text(rule)).collect();
    Ok(Some(RenderedFile {
        path: MODSEC_CUSTOM_RULES_PATH.to_string(),
        content: format!("# Managed by xPanel: deployed custom rules\n{rules}"),
        mode: 0o644,
    }))
}

pub struct WafSiteRender {
    pub http: Vec<String>,
    pub server: Vec<String>,
}

/// The numbers of the rules this file makes for one site, above the ones of the server.
const SITE_LEVEL_RULE: u32 = 430_200;
const SITE_EXCEPTION_RULE: u32 = 430_300;

/// The rule engine of a site that differs from the server's. nginx puts a site's rules before the
/// server's, so a rule here can turn a later one off.
fn site_rules(p: &WafSitePolicy) -> Result<Option<String>> {
    let mut lines = Vec::new();
    match p.rules {
        None => {}
        Some(SiteRules::Watch) => lines.push("SecRuleEngine DetectionOnly".to_string()),
        Some(SiteRules::Stop | SiteRules::Strict) => lines.push("SecRuleEngine On".to_string()),
    }
    if p.rules == Some(SiteRules::Strict) {
        // The name of the setting in rule set 3, then the two names in rule set 4.
        lines.push(format!(
            "SecAction \"id:{SITE_LEVEL_RULE},phase:1,pass,nolog,t:none,setvar:tx.paranoia_level=2,setvar:tx.blocking_paranoia_level=2,setvar:tx.detection_paranoia_level=2\""
        ));
    }
    for (number, exception) in (SITE_EXCEPTION_RULE..).zip(&p.rule_exceptions) {
        let RuleException { rule, path, field } = exception;
        let left_out = match field {
            None => format!("ruleRemoveById={rule}"),
            Some(field) => {
                let plain = |b: u8| b.is_ascii_alphanumeric() || b"_.-[]$:".contains(&b);
                if !field.bytes().all(plain) {
                    return Err(invalid(
                        "rule exception field",
                        field,
                        "must be a plain name",
                    ));
                }
                format!("ruleRemoveTargetById={rule};{field}")
            }
        };
        let action = format!("\"id:{number},phase:1,pass,nolog,t:none,ctl:{left_out}\"");
        lines.push(match path {
            None => format!("SecAction {action}"),
            Some(path) => {
                let plain = |b: u8| b.is_ascii_alphanumeric() || b"/._~-+@:%".contains(&b);
                if !path.starts_with('/') || !path.bytes().all(plain) {
                    return Err(invalid("rule exception path", path, "must be a plain path"));
                }
                format!("SecRule REQUEST_FILENAME \"@streq {path}\" {action}")
            }
        });
    }
    Ok((!lines.is_empty()).then(|| format!("modsecurity_rules '\n{}\n';", lines.join("\n"))))
}

/// The server lines that send a visitor without a valid cookie to the check.
fn visitor_check_lines() -> Vec<String> {
    let mut lines = vec![
        // Not a named location: nginx answers a form sent there with 405.
        format!("error_page 418 =503 {VISITOR_CHECK_PATH}/page;"),
        "if ($xpanel_visitor_unknown) { return 418; }".to_string(),
    ];
    lines.extend(nginx_block(
        &format!("location = {VISITOR_CHECK_PATH}/page"),
        &[
            "internal;".to_string(),
            format!("root {VISITOR_CHECK_DIR};"),
            "default_type text/html;".to_string(),
            "add_header Cache-Control \"no-store\" always;".to_string(),
            "add_header Retry-After 30 always;".to_string(),
            "add_header Vary \"Accept-Language\" always;".to_string(),
            format!("add_header Content-Security-Policy \"{VISITOR_CHECK_CSP}\" always;"),
            "try_files /$xpanel_visitor_page.html =503;".to_string(),
        ],
    ));
    lines.extend(nginx_block(
        &format!("location = {VISITOR_CHECK_PATH}"),
        &[
            "limit_req zone=xpanel_visitor burst=10 nodelay;".to_string(),
            "limit_req zone=xpanel_visitor_all burst=200 nodelay;".to_string(),
            "client_max_body_size 1k;".to_string(),
        ]
        .into_iter()
        .chain(to_the_panel(VISITOR_CHECK_ROUTE))
        .collect::<Vec<_>>(),
    ));
    lines
}

/// Sends a request of a site to the panel's program, with nothing of the site's visitor but the
/// address and the browser.
fn to_the_panel(route: &str) -> Vec<String> {
    vec![
        format!("proxy_pass http://127.0.0.1:12083{route};"),
        format!("include {MANAGEMENT_INGRESS_INCLUDE};"),
        "proxy_set_header Host $host;".to_string(),
        "proxy_set_header X-Forwarded-Proto $scheme;".to_string(),
        "proxy_set_header X-Real-IP $remote_addr;".to_string(),
        "proxy_set_header X-Forwarded-For \"\";".to_string(),
        "proxy_set_header Forwarded \"\";".to_string(),
        "proxy_set_header Cookie \"\";".to_string(),
        "proxy_set_header Authorization \"\";".to_string(),
    ]
}

/// Where a person who opened WordPress from the panel is signed in.
fn site_sign_in_location() -> Vec<String> {
    let mut lines = vec![
        "limit_req zone=xpanel_site_sign_in burst=10 nodelay;".to_string(),
        "client_max_body_size 1k;".to_string(),
        // WordPress starts twice when a plugin stops it.
        "proxy_read_timeout 150s;".to_string(),
    ];
    lines.extend(to_the_panel(SITE_SIGN_IN_ROUTE));
    nginx_block(&format!("location = {SITE_SIGN_IN_PATH}"), &lines)
}

pub fn render_waf_site(
    site_name: &str,
    policy: Option<&WafSitePolicy>,
    modsecurity_present: bool,
    server_policy: Option<&WafGlobalPolicy>,
) -> Result<WafSiteRender> {
    let default_server = WafGlobalPolicy::default();
    let all = server_policy.unwrap_or(&default_server);
    let deny_status = all.deny_status.unwrap_or(403);
    if deny_status != 403 && deny_status != 444 {
        return Err(invalid(
            "denied response",
            &deny_status.to_string(),
            "must be 403 or 444",
        ));
    }
    let default_p = WafSitePolicy::default();
    let p = policy.unwrap_or(&default_p);
    let mut server = vec![
        format!(
            "access_log {NGINX_REFUSED_LOG} xpanel_refused buffer=32k flush=10s if=$xpanel_refused;"
        ),
        format!("if ($xpanel_waf_deny_ip) {{ return {deny_status}; }}"),
        format!("if ($xpanel_waf_deny_ua) {{ return {deny_status}; }}"),
        format!("if ($xpanel_waf_deny_path) {{ return {deny_status}; }}"),
    ];
    let turn_away = |when: &str, reason: &str| {
        format!("if ({when}) {{ set $xpanel_refusal {reason}; return {deny_status}; }}")
    };
    if p.only_through_front && !all.fronts.is_empty() {
        server.push(turn_away("$xpanel_through_front = 0", "direct"));
    }
    if p.holds_visitors {
        let site = normalize_hostname(site_name, "site name")?;
        server.push(turn_away(
            &format!("-f {HELD_DIR}/{site}/$xpanel_visitor"),
            "held",
        ));
    }
    if p.blocks_ai_crawlers {
        server.push(
            "if ($xpanel_crawler_asks = robots) { return 200 \"User-agent: *\\nDisallow: /\\n\"; }"
                .to_string(),
        );
        server.push(turn_away("$xpanel_crawler_asks = page", "crawler"));
    }
    let mut http = Vec::new();
    if p.enabled != Some(false) {
        let id = site_zone_id(site_name);
        for ip in unique_cidrs("denied IP", &p.deny_ips)? {
            server.push(format!("deny {ip};"));
        }
        for r in unique_regexes("denied user agent", &p.deny_user_agents)? {
            server.push(format!(
                "if ($http_user_agent ~* {}) {{ return {deny_status}; }}",
                nginx_regex_quote(&r, "nginx pattern")?
            ));
        }
        for r in unique_regexes("denied path", &p.deny_paths)? {
            server.push(format!(
                "if ($uri ~ {}) {{ return {deny_status}; }}",
                nginx_regex_quote(&r, "nginx pattern")?
            ));
        }
        if let Some(rl) = &p.rate_limit {
            if rl.requests < 1 || rl.requests > 100_000 {
                return Err(invalid(
                    "rate limit",
                    &rl.requests.to_string(),
                    "must be within 1..100000",
                ));
            }
            if rl.burst > 100_000 {
                return Err(invalid(
                    "rate limit burst",
                    &rl.burst.to_string(),
                    "must be within 0..100000",
                ));
            }
            let per = match rl.per {
                RatePer::Second => "s",
                RatePer::Minute => "m",
            };
            http.push(format!(
                "limit_req_zone $xpanel_waf_key zone=xpw_r_{id}:1m rate={}r/{per};",
                rl.requests
            ));
            // Nginx expresses zero burst by omitting the parameter.
            server.push(if rl.burst == 0 {
                format!("limit_req zone=xpw_r_{id};")
            } else {
                let mode = if rl.nodelay == Some(false) {
                    ""
                } else {
                    " nodelay"
                };
                format!("limit_req zone=xpw_r_{id} burst={}{mode};", rl.burst)
            });
        }
        if let Some(conn) = p.conn_limit {
            if !(1..=100_000).contains(&conn) {
                return Err(invalid(
                    "connection limit",
                    &conn.to_string(),
                    "must be within 1..100000",
                ));
            }
            http.push(format!(
                "limit_conn_zone $xpanel_waf_key zone=xpw_c_{id}:1m;"
            ));
            server.push(format!("limit_conn xpw_c_{id} {conn};"));
        }
    }
    if let Some(rate) = all.sign_in_per_minute {
        server.push(format!(
            "limit_req zone=xpanel_sign_in burst={} nodelay;",
            (rate / 3).max(5)
        ));
    }
    if all.check_visitors && !p.open_to_programs {
        server.extend(visitor_check_lines());
    }
    if modsecurity_present && p.modsecurity != Some(false) {
        server.push("modsecurity on;".to_string());
        server.extend(site_rules(p)?);
    }
    Ok(WafSiteRender { http, server })
}

// ---- Account pages, site edge, account edge, autoconfig, probe ----------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountPageKind {
    Default,
    Suspended,
}

/// The largest page the Web Template Editor saves.
pub const ACCOUNT_PAGE_MAX_BYTES: usize = 64 * 1024;

fn account_page_frame(title: &str, body: &str) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><title>{title}</title><style>body{{font-family:system-ui,sans-serif;margin:0;padding:48px 24px;color:#1c2733}}main{{max-width:640px;margin:0 auto}}</style></head><body><main><h1>{title}</h1>{body}</main></body></html>\n"
    )
}

/// The title of the page a site without an index shows.
pub const DEFAULT_PAGE_TITLE: &str = "Default web site page";

/// The page the server ships; `%contact%` is the owner's public contact address.
pub fn shipped_account_page(kind: AccountPageKind) -> String {
    match kind {
        AccountPageKind::Default => account_page_frame(
            DEFAULT_PAGE_TITLE,
            "<p>This site has not published any content yet. If you own it, upload your files to public_html.</p><p>Hosting contact: %contact%</p>",
        ),
        AccountPageKind::Suspended => account_page_frame(
            "This account has been suspended",
            "<p>Contact your hosting provider for more information.</p><p>Hosting contact: %contact%</p>",
        ),
    }
}

/// A plain-text page (an account template's) in the shipped frame: one paragraph per line.
pub fn text_account_page(title: &str, body: &str) -> String {
    let escape = |t: &str| {
        t.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    };
    let paragraphs: String = escape(body)
        .split('\n')
        .map(|line| format!("<p>{line}</p>"))
        .collect();
    account_page_frame(&escape(title), &paragraphs)
}

/// The page of a site whose live transfer takes its last changes. Nobody can edit it, so it speaks
/// to a visitor in both languages.
pub fn moving_page() -> String {
    account_page_frame(
        "This site is being moved",
        "<p>It will be back in a few minutes.</p><section lang=\"ar\" dir=\"rtl\"><h2>يجري نقل هذا الموقع</h2><p>سيعود خلال بضع دقائق.</p></section>",
    )
}

pub fn account_page_dir(kind: AccountPageKind, scope: Option<&str>) -> Result<String> {
    let base = match kind {
        AccountPageKind::Default => XP_DEFAULT_SITE_DIR,
        AccountPageKind::Suspended => XP_SUSPENDED_DIR,
    };
    match scope {
        None | Some("") => Ok(base.to_string()),
        Some(s) => {
            static SCOPE_RE: OnceLock<Regex> = OnceLock::new();
            if !SCOPE_RE
                .get_or_init(|| Regex::new(r"^[a-z0-9][a-z0-9-]{0,99}$").unwrap())
                .is_match(s)
            {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    "invalid account page scope",
                ));
            }
            Ok(format!("{base}/{s}"))
        }
    }
}

pub fn render_account_edge_server(
    policy: Option<&AccountEdgePolicyExt>,
    cache: bool,
) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let deny = policy.map(|p| p.deny.as_slice()).unwrap_or(&[]);
    if deny.len() > 1000 {
        return Err(invalid(
            "blocked addresses",
            &deny.len().to_string(),
            "more than 1000 entries",
        ));
    }
    for entry in deny {
        let c = parse_cidr_strict(entry, "blocked address")?;
        out.push(format!("deny {};", format_cidr(c)));
    }
    let epoch = policy.and_then(|p| p.cache_epoch.as_deref());
    if let Some(ep) = epoch {
        static EPOCH_RE: OnceLock<Regex> = OnceLock::new();
        if !EPOCH_RE
            .get_or_init(|| Regex::new(r"^[a-z0-9]{1,16}$").unwrap())
            .is_match(ep)
        {
            return Err(invalid(
                "cache epoch",
                ep,
                "must be 1-16 lowercase letters or digits",
            ));
        }
    }
    let epoch_val = epoch.map(|e| format!("{e}:")).unwrap_or_default();
    out.push(format!("set $xpanel_cache_epoch \"{epoch_val}\";"));
    if !cache {
        out.push("add_header X-Cache-Status BYPASS always;".to_string());
    }
    Ok(out)
}

fn regex_literal(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if ".*+?^${}()|[]\\".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

pub struct SiteEdgeRender {
    pub http: Vec<String>,
    pub server: Vec<String>,
    pub log_format: &'static str,
}

pub fn render_site_edge(domain: &Domain, serving: bool) -> Result<SiteEdgeRender> {
    // Only what is written here is read here: a wrong rule never keeps a site from being stopped.
    let saved = domain.site.clone().unwrap_or_default();
    let site = assert_site_options(&SiteOptions {
        deny_rules: saved.deny_rules.filter(|_| serving),
        traffic: saved.traffic.filter(|_| serving),
        stopped_message: None,
        expiry_reminder: None,
        ..saved
    })?;
    let mut http = Vec::new();
    let has_settled = domain.expires_at.is_some()
        || !matches!(domain.path_quota_mb, Limit::Unlimited)
        || domain.site.is_some();
    if has_settled {
        let settled_json = serde_json::json!([
            domain.expires_at,
            match domain.path_quota_mb {
                Limit::Unlimited => serde_json::Value::Null,
                Limit::Bounded(n) => serde_json::Value::Number(n.into()),
            },
            domain.site
        ]);
        let hash = &sha256_hex(settled_json.to_string().as_bytes())[..16];
        http.push(format!("# site settings {hash}"));
    }
    let mut server = Vec::new();
    if serving {
        if let Some(rules) = &site.deny_rules {
            for r in rules {
                let dir_pat = if r.directory == "/" {
                    String::new()
                } else {
                    regex_literal(&r.directory)
                };
                let pat = format!(
                    "^{dir_pat}/(?:.*/)?[^/]*\\.(?:{})(?:/|$)",
                    r.extensions.join("|")
                );
                server.push(format!(
                    "if ($uri ~* {}) {{ return 403; }}",
                    nginx_regex_quote(&pat, "nginx pattern")?
                ));
            }
        }
        if let Some(limits) = &site.traffic {
            let id = site_zone_id(&domain.name);
            server.push("limit_conn_status 503;".to_string());
            if let Some(sc) = limits.site_connections {
                http.push(format!("limit_conn_zone $hostname zone=xps_s_{id}:1m;"));
                server.push(format!("limit_conn xps_s_{id} {sc};"));
            }
            if let Some(ic) = limits.ip_connections {
                http.push(format!(
                    "limit_conn_zone $xpanel_waf_key zone=xps_i_{id}:1m;"
                ));
                server.push(format!("limit_conn xps_i_{id} {ic};"));
            }
            if let Some(rate) = limits.rate_kb_per_connection {
                server.push(format!("limit_rate {rate}k;"));
            }
        }
    }
    let log_format = if site.visitor_log_off == Some(true) {
        "xpanel_usage"
    } else {
        "xpanel_metrics"
    };
    Ok(SiteEdgeRender {
        http,
        server,
        log_format,
    })
}

/// Root's mount point in each home. An older systemd closes it to the account, so whatever reads
/// a whole home as the account leaves it out.
pub const ACCOUNT_PROBE_FOLDER: &str = ".xpanel-probe";

/// Where the account's PHP-FPM unit mounts the probe; systemd creates it root-owned.
pub fn account_probe_target(home: &str) -> String {
    format!("{home}/{ACCOUNT_PROBE_FOLDER}")
}

pub fn account_probe_paths(account: &Account) -> Result<(String, String)> {
    let runtime = format!("{ACCOUNT_PROBE_RUNTIME}/{}", account.uid);
    Ok((runtime, account_probe_target(&account.home)))
}

pub fn account_probe_nginx_location(account: &Account) -> Result<Vec<String>> {
    let (runtime, _) = account_probe_paths(account)?;
    Ok(vec![
        format!("location = {ACCOUNT_PROBE_ROUTE} {{"),
        "    access_log off;".to_string(),
        "    gzip off;".to_string(),
        "    fastcgi_buffering off;".to_string(),
        "    fastcgi_request_buffering off;".to_string(),
        "    fastcgi_keep_conn off;".to_string(),
        "    fastcgi_pass_request_headers off;".to_string(),
        "    fastcgi_connect_timeout 2s;".to_string(),
        format!(
            "    fastcgi_read_timeout {}s;",
            ACCOUNT_PROBE_HOLD_SECONDS + 5
        ),
        "    fastcgi_send_timeout 5s;".to_string(),
        "    fastcgi_param REQUEST_METHOD $request_method;".to_string(),
        "    fastcgi_param SCRIPT_NAME $uri;".to_string(),
        "    fastcgi_param REQUEST_URI $request_uri;".to_string(),
        "    fastcgi_param SERVER_NAME $server_name;".to_string(),
        "    fastcgi_param HTTP_HOST $host;".to_string(),
        "    fastcgi_param CONTENT_LENGTH $content_length;".to_string(),
        "    fastcgi_param HTTP_X_XPANEL_PROBE_ADMISSION $http_x_xpanel_probe_admission;"
            .to_string(),
        format!("    fastcgi_pass unix:{runtime}/ingress.sock;"),
        "}".to_string(),
    ])
}

/// What mail programs are told about one domain whose mail this server keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailAutoconfig {
    /// The mail server's name for programs outside, one a trusted certificate covers.
    pub hostname: String,
    /// The names that answer besides the domain's own site, `autoconfig.` and `autodiscover.` of
    /// the domain, each with the trusted pair that covers it.
    pub names: Vec<(String, Option<MailTls>)>,
}

/// The settings document of Thunderbird and the programs that read the same one. It names the
/// ports the firewall opens to them, each encrypted.
pub fn render_autoconfig_xml(domain: &str, hostname: &str) -> Result<String> {
    let domain = normalize_hostname(domain, "mail domain")?;
    let host = normalize_hostname(hostname, "mail hostname")?;
    let server = |tag: &str, kind: &str, port: u16, socket: &str| {
        format!(
            "<{tag} type=\"{kind}\"><hostname>{host}</hostname><port>{port}</port><socketType>{socket}</socketType><authentication>password-cleartext</authentication><username>%EMAILADDRESS%</username></{tag}>"
        )
    };
    Ok(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><clientConfig version=\"1.1\"><emailProvider id=\"{domain}\"><domain>{domain}</domain><displayName>{domain}</displayName><displayShortName>{domain}</displayShortName>{}{}{}</emailProvider></clientConfig>",
        server("incomingServer", "imap", 993, "SSL"),
        server("outgoingServer", "smtp", 465, "SSL"),
        server("outgoingServer", "smtp", 587, "STARTTLS"),
    ))
}

/// The host name nginx asks itself for Outlook's settings; no site can have it.
const AUTODISCOVER_NAME: &str = "autodiscover.invalid";

/// Outlook's settings. Without a login name in them Outlook signs in with the part before the `@`,
/// so they repeat the address of the question, which is in its body. nginx reads a body only for a
/// request it passes on: the sites pass this one on to the server block here.
pub fn autodiscover_file(os: &XpanelOsProfile) -> RenderedFile {
    let protocol = |kind: &str, port: u16, more: &str| {
        format!(
            "<Protocol><Type>{kind}</Type><Server>$http_x_mail_host</Server><Port>{port}</Port><LoginName>$http_x_mail_login</LoginName><DomainRequired>off</DomainRequired><SPA>off</SPA><SSL>on</SSL><AuthRequired>on</AuthRequired>{more}</Protocol>"
        )
    };
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><Autodiscover xmlns=\"http://schemas.microsoft.com/exchange/autodiscover/responseschema/2006\"><Response xmlns=\"http://schemas.microsoft.com/exchange/autodiscover/outlook/responseschema/2006a\"><Account><AccountType>email</AccountType><Action>settings</Action>{}{}</Account></Response></Autodiscover>",
        protocol("IMAP", 993, ""),
        protocol(
            "SMTP",
            465,
            "<UsePOPAuth>on</UsePOPAuth><SMTPLast>off</SMTPLast>"
        ),
    );
    let mut lines = vec!["# Managed by xPanel: the mail settings Outlook asks for.".to_string()];
    lines.extend(nginx_block(
        "map $request_body $xpanel_mail_login",
        &["\"~*<EMailAddress>\\s*(?<xpanel_login>[a-z0-9._+-]{1,64}@[a-z0-9.-]{1,253})\\s*</EMailAddress>\" $xpanel_login;".to_string()],
    ));
    let mut server = vec![
        "listen 80;".to_string(),
        format!("server_name {AUTODISCOVER_NAME};"),
        "access_log off;".to_string(),
    ];
    server.extend(nginx_block(
        "location /",
        &[
            "default_type application/xml;".to_string(),
            // `return` comes before `allow` and `deny`, which would never be asked here.
            "if ($server_addr != 127.0.0.1) { return 404; }".to_string(),
            "if ($http_x_mail_host !~ \"^[a-z0-9.-]{1,253}$\") { return 400; }".to_string(),
            "if ($http_x_mail_login !~* \"^[a-z0-9._+-]{1,64}@[a-z0-9.-]{1,253}$\") { return 400; }"
                .to_string(),
            format!("return 200 '{xml}';"),
        ],
    ));
    lines.extend(nginx_block("server", &server));
    RenderedFile {
        path: format!("{}/000-xpanel-autodiscover.conf", os.paths.nginx_vhost_dir),
        content: format!("{}\n", lines.join("\n")),
        mode: 0o644,
    }
}

/// The locations that answer mail programs in a server block: Thunderbird's document at `path` and
/// Outlook's. `asked` holds each host name that answers, its domain and the settings of that one;
/// the block's other names, an alias whose mail is elsewhere among them, answer 404.
fn mail_autoconfig_locations(
    path: &str,
    asked: &[(&str, &str, &MailAutoconfig)],
) -> Result<Vec<String>> {
    if asked.is_empty() {
        return Ok(Vec::new());
    }
    let mut document = vec![
        "default_type application/xml;".to_string(),
        "add_header Cache-Control \"no-cache\" always;".to_string(),
    ];
    let mut outlook = vec!["set $xpanel_mail_host \"\";".to_string()];
    for (name, domain, settings) in asked {
        let xml = render_autoconfig_xml(domain, &settings.hostname)?;
        let when = format!(
            "if ($host = \"{}\")",
            normalize_hostname(name, "host name")?
        );
        let answer = format!("return 200 {};", nginx_quote(&xml, "mail client document")?);
        document.extend(nginx_block(&when, &[answer]));
        let host = normalize_hostname(&settings.hostname, "mail hostname")?;
        outlook.extend(nginx_block(
            &when,
            &[format!("set $xpanel_mail_host \"{host}\";")],
        ));
    }
    document.push("return 404;".to_string());
    outlook.extend([
        "if ($xpanel_mail_host = \"\") { return 404; }".to_string(),
        format!("proxy_set_header Host {AUTODISCOVER_NAME};"),
        "proxy_set_header X-Mail-Host $xpanel_mail_host;".to_string(),
        "proxy_set_header X-Mail-Login $xpanel_mail_login;".to_string(),
        "proxy_pass http://127.0.0.1:80;".to_string(),
    ]);
    let mut out = nginx_block(&format!("location = {path}"), &document);
    out.extend(nginx_block(
        "location ~* ^/autodiscover/autodiscover\\.xml$",
        &outlook,
    ));
    Ok(out)
}

// ---- NGINX Main ---------------------------------------------------------------------------------

const METRICS_FORMAT: &[&str] = &[
    "'{\"time\":\"$time_iso8601\",\"host\":\"$host\",\"ip\":\"$remote_addr\",\"method\":\"$request_method\",'",
    "'\"uri\":\"$request_uri\",\"status\":$status,\"body_bytes\":$body_bytes_sent,\"bytes\":$bytes_sent,'",
    "'\"request_bytes\":$request_length,\"request_time\":$request_time,'",
    "'\"scheme\":\"$scheme\",\"protocol\":\"$server_protocol\",'",
    "'\"upstream_time\":\"$upstream_response_time\",\"cache\":\"$upstream_cache_status\",'",
    "'\"referer\":\"$http_referer\",\"agent\":\"$http_user_agent\"}'",
];

const USAGE_FORMAT: &[&str] = &[
    "'{\"time\":\"$time_iso8601\",\"host\":\"$host\",\"ip\":\"-\",\"method\":\"-\",'",
    "'\"uri\":\"-\",\"status\":$status,\"body_bytes\":$body_bytes_sent,\"bytes\":$bytes_sent,'",
    "'\"request_bytes\":$request_length,\"request_time\":$request_time,'",
    "'\"scheme\":\"$scheme\",\"protocol\":\"$server_protocol\",'",
    "'\"upstream_time\":\"$upstream_response_time\",\"cache\":\"$upstream_cache_status\",'",
    "'\"referer\":\"\",\"agent\":\"\"}'",
];

pub fn render_nginx_main(
    settings: &ServerSettings,
    os: &XpanelOsProfile,
    trusted_proxy_policy: Option<&TrustedProxyPolicy>,
    edge: Option<&EdgeExtras>,
) -> Result<RenderedFile> {
    let n = crate::validate::validate_nginx_workers(&settings.nginx)?;
    let w = assert_web_directives(settings)?;
    let e = edge.cloned().unwrap_or_default();
    if e.trusted_proxies.is_some() || e.real_ip_header.is_some() {
        return Err(invalid(
            "real IP authority",
            "unsupported top-level edge extras",
            "use the guarded canonical trusted proxy policy",
        ));
    }
    let user = assert_system_user(&os.paths.nginx_user, "nginx user")?;
    let root = assert_safe_abs_path(&os.paths.nginx_root, "nginx root")?;
    let vhost_dir = assert_safe_abs_path(&os.paths.nginx_vhost_dir, "nginx vhost dir")?;

    let raw_modules = e
        .nginx_module_includes
        .clone()
        .unwrap_or_else(|| nginx_module_includes(os));
    let mut modules = Vec::with_capacity(raw_modules.len());
    for m in &raw_modules {
        modules.push(assert_include_glob(m, "nginx module include")?.to_string());
    }
    let cache_mb = e.proxy_cache_max_mb.unwrap_or(1024);
    if !(16..=1_048_576).contains(&cache_mb) {
        return Err(invalid(
            "proxy cache size (MB)",
            &cache_mb.to_string(),
            "must be within 16..1048576",
        ));
    }

    let default_tp = TrustedProxyPolicy::default();
    let real_ip_text = render_trusted_proxy_real_ip(trusted_proxy_policy.unwrap_or(&default_tp))?;
    let waf_http = render_waf_http(e.waf.as_ref(), e.modsecurity.as_ref())?;

    let mut http = vec![
        format!("include {root}/mime.types;"),
        "default_type application/octet-stream;".to_string(),
        "server_tokens off;".to_string(),
        "sendfile on;".to_string(),
        "tcp_nopush on;".to_string(),
        "tcp_nodelay on;".to_string(),
        format!("keepalive_timeout {}s;", n.keepalive_timeout_sec),
        "types_hash_max_size 4096;".to_string(),
        "server_names_hash_bucket_size 512;".to_string(),
        "server_names_hash_max_size 16384;".to_string(),
        "variables_hash_max_size 2048;".to_string(),
        // The name of a site's own header has up to 64 characters.
        "proxy_headers_hash_bucket_size 128;".to_string(),
        "map_hash_bucket_size 128;".to_string(),
        format!("client_max_body_size {}m;", w.client_max_body_mb),
        String::new(),
        "log_format xpanel_metrics escape=json".to_string(),
    ];
    let metrics_vec: Vec<String> = METRICS_FORMAT.iter().map(|s| (*s).to_string()).collect();
    http.extend(indent_lines(&metrics_vec, 1));
    http.push("    ;".to_string());
    http.push("log_format xpanel_usage escape=json".to_string());
    let usage_vec: Vec<String> = USAGE_FORMAT.iter().map(|s| (*s).to_string()).collect();
    http.extend(indent_lines(&usage_vec, 1));
    http.push("    ;".to_string());
    // Panel links carry credentials in their query (OIDC code and state, sign-in and webhook
    // tokens), so the http-level log keeps only the path.
    http.extend(nginx_block(
        "map $request_uri $xpanel_request_path",
        &["\"~^(?<xpanel_path>[^?]*)\" $xpanel_path;".to_string()],
    ));
    http.push("log_format xpanel_panel escape=json".to_string());
    let panel_vec: Vec<String> = METRICS_FORMAT
        .iter()
        .map(|s| s.replace("$request_uri", "$xpanel_request_path"))
        .collect();
    http.extend(indent_lines(&panel_vec, 1));
    http.push("    ;".to_string());
    http.push(format!("access_log {NGINX_PANEL_ACCESS_LOG} xpanel_panel;"));
    http.push(
        "log_format xpanel_refused '$xpanel_refused $remote_addr $request_method $host $xpanel_request_path';"
            .to_string(),
    );
    http.push(String::new());
    http.extend(real_ip_text.trim_end().split('\n').map(|s| s.to_string()));
    http.push(String::new());
    let protos: Vec<&str> = w.tls_protocols.iter().map(|p| p.as_str()).collect();
    http.push(format!("ssl_protocols {};", protos.join(" ")));
    http.push(format!("ssl_ciphers {};", w.tls_ciphers));
    http.extend([
        "ssl_prefer_server_ciphers off;".to_string(),
        "ssl_session_cache shared:xpanel_tls:32m;".to_string(),
        "ssl_session_timeout 1d;".to_string(),
        "ssl_session_tickets off;".to_string(),
        String::new(),
    ]);
    if w.gzip.enabled {
        http.extend([
            "gzip on;".to_string(),
            format!("gzip_comp_level {};", w.gzip.level),
            "gzip_vary on;".to_string(),
            "gzip_proxied any;".to_string(),
            "gzip_min_length 1024;".to_string(),
            "gzip_types text/plain text/css text/xml application/json application/javascript application/xml application/rss+xml image/svg+xml;".to_string(),
        ]);
    } else {
        http.push("gzip off;".to_string());
    }
    http.extend([
        String::new(),
        "# responses only: Nginx never reads customer files".to_string(),
        format!(
            "proxy_cache_path {XP_NGINX_CACHE_DIR} levels=1:2 keys_zone=xpanel_cache:64m max_size={cache_mb}m inactive=60m use_temp_path=off;"
        ),
    ]);
    http.extend(nginx_block(
        "map $request_method $xpanel_nocache_method",
        &[
            "GET 0;".to_string(),
            "HEAD 0;".to_string(),
            "default 1;".to_string(),
        ],
    ));
    http.extend(nginx_block(
        "map $http_cookie $xpanel_nocache_cookie",
        &["\"\" 0;".to_string(), "default 1;".to_string()],
    ));
    http.extend(nginx_block(
        "map $http_upgrade $xpanel_connection",
        &["\"\" close;".to_string(), "default upgrade;".to_string()],
    ));
    http.extend([
        "proxy_http_version 1.1;".to_string(),
        "proxy_connect_timeout 10s;".to_string(),
        format!("proxy_send_timeout {}s;", w.timeout_sec),
        format!("proxy_read_timeout {}s;", w.timeout_sec),
        "proxy_buffers 16 16k;".to_string(),
        "proxy_buffer_size 16k;".to_string(),
        String::new(),
    ]);
    http.extend(waf_http.trim_end().split('\n').map(|s| s.to_string()));
    http.push(String::new());
    http.extend(include_lines("http", &w.includes.nginx_http));
    let vhost_glob_raw = format!("{vhost_dir}/*.conf");
    let vhost_glob = assert_include_glob(&vhost_glob_raw, "include path")?;
    http.push(format!("include {vhost_glob};"));
    // After the accounts' own: of two servers with one name nginx takes the first.
    http.push(format!("include {CONVERTING_SITES}/*.conf;"));

    let mut lines = vec![
        "# Managed by xPanel. Changes are overwritten on the next config generation.".to_string(),
        format!("user {user};"),
        format!("worker_processes {};", n.worker_processes),
        format!("worker_rlimit_nofile {};", n.worker_rlimit_nofile),
        "pid /run/nginx.pid;".to_string(),
        format!("error_log {NGINX_ERROR_LOG} warn;"),
    ];
    for m in modules {
        lines.push(format!("include {m};"));
    }
    lines.push(String::new());
    lines.extend(nginx_block(
        "events",
        &[
            format!("worker_connections {};", n.worker_connections),
            format!(
                "multi_accept {};",
                if n.multi_accept { "on" } else { "off" }
            ),
        ],
    ));
    lines.push(String::new());
    lines.extend(nginx_block("http", &http));

    Ok(RenderedFile {
        path: format!("{root}/nginx.conf"),
        content: format!("{}\n", lines.join("\n")),
        mode: 0o644,
    })
}

const NGINX_STATUS_DIRECTORY: &str = "nginx-xpanel-status";

pub fn nginx_status_directory() -> String {
    format!("/run/{NGINX_STATUS_DIRECTORY}")
}

pub fn nginx_status_socket() -> String {
    format!("{}/status.sock", nginx_status_directory())
}

/// The open files nginx gets: what root saved, and never less than what it needs. That is a client
/// and an upstream for every connection, and the access and the error log of each site, which a
/// reload holds twice while the old workers end. The step to the next power of two keeps the
/// restarts for a new limit rare.
pub fn nginx_open_files(n: &NginxWorkers, sites: usize) -> u32 {
    let logs = u32::try_from(sites).unwrap_or(u32::MAX).saturating_mul(4);
    let needed = n
        .worker_connections
        .saturating_mul(2)
        .saturating_add(logs)
        .saturating_add(256);
    if needed <= n.worker_rlimit_nofile {
        return n.worker_rlimit_nofile;
    }
    needed
        .checked_next_power_of_two()
        .map_or(NOFILE_MAX, |files| files.min(NOFILE_MAX))
}

pub const NGINX_LIMITS_DROPIN: &str = "/etc/systemd/system/nginx.service.d/90-xpanel-limits.conf";

/// nginx starts with the open-file limit `worker_rlimit_nofile` names, so it never raises its
/// own hard limit: SELinux refuses that to httpd_t unless `httpd_setrlimit` is on, and the workers
/// would stay at the default 1024 open files.
pub fn nginx_limits_dropin(settings: &ServerSettings) -> Result<RenderedFile> {
    let n = crate::validate::validate_nginx_workers(&settings.nginx)?;
    Ok(RenderedFile {
        path: NGINX_LIMITS_DROPIN.to_string(),
        content: format!(
            "# Managed by xPanel. Changes are overwritten on the next config generation.\n[Service]\nLimitNOFILE={}\nRuntimeDirectory={NGINX_STATUS_DIRECTORY}\nRuntimeDirectoryMode=0700\n",
            n.worker_rlimit_nofile
        ),
        mode: 0o644,
    })
}

/// `unit` starts again `after` seconds after it ended by itself or could not start, for as long as
/// it takes. The packages leave nginx down after that, Apache and MariaDB too unless they aborted,
/// and the PostgreSQL of Debian and Ubuntu always.
pub fn restart_dropin(unit: &str, after: u8) -> RenderedFile {
    RenderedFile {
        path: format!("/etc/systemd/system/{unit}.service.d/90-xpanel-restart.conf"),
        content: format!(
            "# Managed by xPanel. Changes are overwritten on the next config generation.\n[Unit]\nStartLimitIntervalSec=0\n\n[Service]\nRestart=on-failure\nRestartSec={after}\n"
        ),
        mode: 0o644,
    }
}

pub fn nginx_edge_dirs(os: &XpanelOsProfile) -> Result<Vec<HostAction>> {
    let user = assert_system_user(&os.paths.nginx_user, "nginx user")?.to_string();
    let cache_parent = XP_NGINX_CACHE_DIR
        .rsplit_once('/')
        .map(|(p, _)| p)
        .unwrap_or("/var/cache");
    let share_parent = XP_SUSPENDED_DIR
        .rsplit_once('/')
        .map(|(p, _)| p)
        .unwrap_or("/usr/share");
    Ok(vec![
        // nginx -t binds Unix listeners before the service starts. systemd recreates
        // this directory on subsequent boots with the same restricted permissions.
        HostAction::EnsureDir {
            path: nginx_status_directory(),
            mode: 0o700,
            owner: "root".to_string(),
            group: "root".to_string(),
        },
        HostAction::EnsureDir {
            path: cache_parent.to_string(),
            mode: 0o711,
            owner: "root".to_string(),
            group: "root".to_string(),
        },
        HostAction::EnsureDir {
            path: XP_NGINX_CACHE_DIR.to_string(),
            mode: 0o700,
            owner: user.clone(),
            group: user.clone(),
        },
        HostAction::EnsureDir {
            path: XP_NGINX_LOG_DIR.to_string(),
            mode: 0o750,
            owner: "root".to_string(),
            group: user,
        },
        HostAction::EnsureDir {
            path: XP_ACME_DIR.to_string(),
            mode: 0o755,
            owner: "root".to_string(),
            group: "root".to_string(),
        },
        HostAction::EnsureDir {
            path: share_parent.to_string(),
            mode: 0o755,
            owner: "root".to_string(),
            group: "root".to_string(),
        },
        HostAction::EnsureDir {
            path: XP_SUSPENDED_DIR.to_string(),
            mode: 0o755,
            owner: "root".to_string(),
            group: "root".to_string(),
        },
        HostAction::EnsureDir {
            path: XP_DEFAULT_SITE_DIR.to_string(),
            mode: 0o755,
            owner: "root".to_string(),
            group: "root".to_string(),
        },
    ])
}

pub fn nginx_config_test(os: &XpanelOsProfile) -> Result<ConfigTest> {
    let root = assert_safe_abs_path(&os.paths.nginx_root, "nginx root")?;
    let bin = assert_safe_abs_path(&os.bin.nginx, "nginx binary")?;
    Ok(ConfigTest {
        name: "nginx".to_string(),
        argv: vec![
            bin.to_string(),
            "-t".to_string(),
            "-q".to_string(),
            "-c".to_string(),
            format!("{root}/nginx.conf"),
        ],
    })
}

// ---- NGINX Sites & Default Site -----------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct AppRoute {
    pub path: String,
    pub socket: String,
}

/// The names that lead to the panel: its own one, where every port answers, and the two before it
/// that lead a browser to xWHM and xMail without a port. Only the first must point to the server.
/// No name stands before an address, so there all three are the address.
pub fn panel_names(name: &str) -> [String; 3] {
    if name.parse::<std::net::IpAddr>().is_ok() {
        return [(); 3].map(|()| name.to_owned());
    }
    [
        name.to_owned(),
        format!("whm.{name}"),
        format!("mail.{name}"),
    ]
}

#[derive(Debug, Clone)]
pub struct PanelRedirect {
    pub path: String,
    pub origin: String,
}

#[derive(Debug, Clone)]
pub struct SiteCompression {
    pub mode: CompressionMode,
    pub types: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompressionMode {
    Disabled,
    All,
    Types,
}

#[derive(Debug, Clone)]
pub struct ProxyRule {
    pub path: String,
    pub target: String,
    pub options: ProxyOptions,
    pub pinned_address: Option<String>,
}

/// Rules one account keeps across its sites.
pub const PROXY_RULES_MAX: usize = 64;

/// A path-scoped reverse proxy rule of one site, saved by the server administrator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProxyRuleEntry {
    pub domain: String,
    pub path: String,
    pub target: String,
    pub options: ProxyOptions,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_address: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProxyRulesRecord {
    pub version: u8,
    pub rules: Vec<ProxyRuleEntry>,
    pub updated_at: String,
}

impl ProxyRulesRecord {
    /// `None` for anything but a canonical record: version 1, bounded, one rule per site path.
    pub fn parse(raw: &serde_json::Value) -> Option<Self> {
        let rec: Self = serde_json::from_value(raw.clone()).ok()?;
        let keys: BTreeSet<(&str, &str)> = rec
            .rules
            .iter()
            .map(|r| (r.domain.as_str(), r.path.as_str()))
            .collect();
        (rec.version == 1 && rec.rules.len() <= PROXY_RULES_MAX && keys.len() == rec.rules.len())
            .then_some(rec)
    }

    /// The rules keyed by the site's domain name, as `NginxSiteOptions::proxy_rules` takes them.
    pub fn by_domain(&self) -> BTreeMap<String, Vec<ProxyRule>> {
        let mut out: BTreeMap<String, Vec<ProxyRule>> = BTreeMap::new();
        for r in &self.rules {
            out.entry(r.domain.clone()).or_default().push(ProxyRule {
                path: r.path.clone(),
                target: r.target.clone(),
                options: r.options.clone(),
                pinned_address: r.pinned_address.clone(),
            });
        }
        out
    }
}

#[derive(Debug, Clone, Default)]
pub struct NginxSiteOptions {
    pub waf: BTreeMap<String, WafSitePolicy>,
    pub cache: Option<bool>,
    pub now_ms: Option<i64>,
    pub app_routes: BTreeMap<String, Vec<AppRoute>>,
    pub dedicated_addresses: BTreeSet<String>,
    pub proxy_rules: BTreeMap<String, Vec<ProxyRule>>,
    pub proxy_projects: Vec<crate::proxy_projects::ProxyProject>,
    /// Host names a site or an earlier proxy project already serves on this server; a proxy
    /// project never takes them over.
    pub claimed_names: BTreeSet<String>,
    /// Owners of the server's names; a proxy project on a name another owner holds, or under
    /// one, is never rendered.
    pub name_owners: xpanel_core::domain_names::NameOwners,
    pub loopback_port_sockets: BTreeMap<u16, String>,
    pub account_edge: Option<AccountEdgePolicyExt>,
    /// What mail programs are told, by domain; one without an entry answers nothing of the kind.
    pub mail_autoconfig: BTreeMap<String, MailAutoconfig>,
    /// The names that serve a policy for incoming mail (MTA-STS), each with its certificate and
    /// the policy.
    pub mail_policies: Vec<(String, MailTls, crate::mta_sts::Policy)>,
    /// The sites with such documents of their own, which stay what those sites answer.
    pub own_mail_documents: BTreeSet<String>,
    pub cal_dav_names: Vec<String>,
    pub compression: Option<SiteCompression>,
    pub panel_redirects: Vec<PanelRedirect>,
    pub page_scope: Option<String>,
    pub edge: Option<EdgeExtras>,
    /// Response headers and cache paths of the account's sites, by site name.
    pub responses: BTreeMap<String, SiteResponses>,
}

#[derive(Debug, Clone, Default)]
struct BindSpec {
    v4: Option<String>,
    v6: Option<String>,
    default4: bool,
    default6: bool,
}

fn listen_lines(port: u16, e: &EdgeExtras, extra: &str, bind: Option<&BindSpec>) -> Vec<String> {
    let h2 = if port == 443 && e.http2.unwrap_or(NginxHttp2Style::Listen) == NginxHttp2Style::Listen
    {
        " http2"
    } else {
        ""
    };
    let ssl = if port == 443 { " ssl" } else { "" };
    let flag = |on: bool| if on { " default_server" } else { "" };
    let v4_prefix = bind
        .and_then(|b| b.v4.as_deref())
        .map(|a| format!("{a}:"))
        .unwrap_or_default();
    let d4 = bind.map(|b| b.default4).unwrap_or(false);
    let mut out = vec![format!(
        "listen {v4_prefix}{port}{ssl}{h2}{extra}{};",
        flag(d4)
    )];
    if e.ipv6 != Some(false) {
        let v6_addr = bind.and_then(|b| b.v6.as_deref()).unwrap_or("::");
        let d6 = bind.map(|b| b.default6).unwrap_or(false);
        out.push(format!(
            "listen [{v6_addr}]:{port}{ssl}{h2}{extra}{};",
            flag(d6)
        ));
    }
    if port == 443 && e.http2 == Some(NginxHttp2Style::Directive) {
        out.push("http2 on;".to_string());
    }
    out
}

fn acme_location() -> Vec<String> {
    nginx_block(
        "location ^~ /.well-known/acme-challenge/",
        &[
            format!("alias {XP_ACME_DIR}/;"),
            "default_type text/plain;".to_string(),
        ],
    )
}

fn suspended_locations(page_scope: Option<&str>) -> Result<Vec<String>> {
    let dir = account_page_dir(AccountPageKind::Suspended, page_scope)?;
    let retry = if page_scope == Some(MOVING_PAGE_SCOPE) {
        60
    } else {
        3600
    };
    let mut out = vec!["error_page 404 503 /index.html;".to_string()];
    out.extend(nginx_block(
        "location = /index.html",
        &[
            format!("root {dir};"),
            "internal;".to_string(),
            format!("add_header Retry-After {retry} always;"),
        ],
    ));
    out.extend(nginx_block("location /", &["return 503;".to_string()]));
    Ok(out)
}

/// Closes the sites of the copy a live transfer makes: what a visitor writes there before the
/// switch, the last sync undoes. This server itself still reaches them, to compare the copy. The
/// address is the connection's own, which no header changes.
fn arriving_lines() -> Result<Vec<String>> {
    let page = nginx_quote(moving_page().trim_end(), "nginx value")?;
    let mut out = nginx_block(
        "if ($realip_remote_addr != 127.0.0.1)",
        &["return 503;".to_string()],
    );
    out.push("error_page 503 @moving;".to_string());
    out.extend(nginx_block(
        "location @moving",
        &[
            "default_type text/html;".to_string(),
            "add_header Cache-Control \"no-store\" always;".to_string(),
            "add_header Retry-After 60 always;".to_string(),
            format!("return 503 {page};"),
        ],
    ));
    Ok(out)
}

fn bandwidth_limit_locations() -> Result<Vec<String>> {
    Ok(nginx_block(
        "location /",
        &[
            "default_type text/html;".to_string(),
            "add_header Cache-Control \"no-store\" always;".to_string(),
            "add_header Retry-After 3600 always;".to_string(),
            format!(
                "return 503 {};",
                nginx_quote(BANDWIDTH_LIMIT_PAGE, "nginx value")?
            ),
        ],
    ))
}

struct ProxyTarget {
    url: String,
    tls: bool,
    pre: Vec<String>,
    options: Option<ProxyOptions>,
    host: Option<String>,
    ssl_name: Option<String>,
}

/// The headers a site adds to its answers. nginx adds those of a server block only in a location
/// that adds none itself.
fn site_header_lines(site: &SiteResponses) -> Result<Vec<String>> {
    let line = |(name, value): (&String, &String)| {
        let value = nginx_quote(value, "header value")?;
        Ok(format!("add_header {name} {value} always;"))
    };
    site.custom_headers.iter().map(line).collect()
}

/// A site's headers and cache paths in its server blocks. A header the site's program sends too
/// is left out, so the browser gets one value.
fn site_response_lines(site: &SiteResponses) -> Result<Vec<String>> {
    assert_site_responses(site)?;
    let names = site.custom_headers.keys();
    let mut out: Vec<String> = names.map(|n| format!("proxy_hide_header {n};")).collect();
    out.extend(site_header_lines(site)?);
    if !site.cache_bypass_paths.is_empty() {
        out.push("set $xpanel_nocache_path \"\";".to_string());
    }
    for path in &site.cache_bypass_paths {
        let start = nginx_regex_quote(&format!("^{}", regex_literal(path)), "nginx pattern")?;
        out.push(format!(
            "if ($uri ~ {start}) {{ set $xpanel_nocache_path 1; }}"
        ));
    }
    Ok(out)
}

/// `cache` is the site whose answers may come from the cache; without one nothing is cached.
fn proxy_location(t: &ProxyTarget, cache: Option<&SiteResponses>, at: &str) -> Result<Vec<String>> {
    let mut body = t.pre.clone();
    body.push(format!("proxy_pass {};", t.url));
    if let Some(h) = &t.host {
        body.push(format!("proxy_set_header Host {h};"));
    } else if t
        .options
        .as_ref()
        .is_some_and(|o| o.host_header == HostHeaderMode::Upstream)
    {
        body.push("proxy_set_header Host $proxy_host;".to_string());
    } else {
        body.push("proxy_set_header Host $host;".to_string());
    }
    body.extend([
        "proxy_set_header X-Real-IP $remote_addr;".to_string(),
        "proxy_set_header X-Forwarded-For $remote_addr;".to_string(),
        "proxy_set_header Forwarded \"\";".to_string(),
        "proxy_set_header X-Forwarded-Proto $scheme;".to_string(),
        "proxy_set_header X-Forwarded-Host $host;".to_string(),
        "proxy_set_header X-Forwarded-Port $server_port;".to_string(),
    ]);
    if t.options.as_ref().is_some_and(|o| !o.websocket) {
        body.push("proxy_set_header Upgrade \"\";".to_string());
        body.push("proxy_set_header Connection close;".to_string());
    } else {
        body.push("proxy_set_header Upgrade $http_upgrade;".to_string());
        body.push("proxy_set_header Connection $xpanel_connection;".to_string());
    }
    body.push("proxy_set_header Proxy \"\";".to_string());
    if let Some(opts) = &t.options {
        for h in &opts.headers {
            body.push(format!(
                "proxy_set_header {} {};",
                h.name,
                nginx_quote(&h.value, "proxy header value")?
            ));
        }
    }
    if t.tls {
        body.push("proxy_ssl_server_name on;".to_string());
        if let Some(sn) = &t.ssl_name {
            body.push(format!("proxy_ssl_name {sn};"));
        }
    }
    if let Some(site) = cache {
        let path = if site.cache_bypass_paths.is_empty() {
            ""
        } else {
            " $xpanel_nocache_path"
        };
        body.extend([
            "proxy_cache xpanel_cache;".to_string(),
            "proxy_cache_key $xpanel_cache_epoch$scheme://$host$request_uri;".to_string(),
            "proxy_cache_methods GET HEAD;".to_string(),
            format!("proxy_cache_bypass $xpanel_nocache_method $xpanel_nocache_cookie $http_authorization{path};"),
            format!("proxy_no_cache $xpanel_nocache_method $xpanel_nocache_cookie $http_authorization $upstream_http_set_cookie{path};"),
            "proxy_cache_use_stale error timeout updating http_502 http_503 http_504;".to_string(),
            "proxy_cache_lock on;".to_string(),
            "add_header X-Cache-Status $upstream_cache_status always;".to_string(),
        ]);
        body.extend(site_header_lines(site)?);
    }
    let head = if at == "/" {
        "location /".to_string()
    } else {
        format!("location ^~ {at}/")
    };
    Ok(nginx_block(&head, &body))
}

fn app_locations(routes: &[AppRoute]) -> Result<(Vec<String>, Option<Vec<String>>)> {
    static SOCK_RE: OnceLock<Regex> = OnceLock::new();
    let sre = SOCK_RE.get_or_init(|| {
        Regex::new(r"^/run/xpanel-app-proxy/[a-z][a-z0-9]{0,15}-[a-z0-9](?:[a-z0-9-]{0,30}[a-z0-9])?\.sock$").unwrap()
    });
    let mut seen = BTreeSet::new();
    let mut root = None;
    let mut paths = Vec::new();
    for r in routes {
        if !is_proxy_rule_path(&r.path) || !seen.insert(r.path.clone()) {
            return Err(invalid(
                "app route path",
                &r.path,
                "must be / or a unique lowercase path without trailing slash",
            ));
        }
        if !sre.is_match(&r.socket) {
            return Err(invalid(
                "app route socket",
                &r.socket,
                "must be an xPanel app front socket",
            ));
        }
        let target = ProxyTarget {
            url: format!("http://unix:{}:", r.socket),
            tls: false,
            pre: Vec::new(),
            options: None,
            host: None,
            ssl_name: None,
        };
        if r.path == "/" {
            root = Some(proxy_location(&target, None, "/")?);
        } else {
            paths.extend(nginx_block(
                &format!("location = {}", r.path),
                &[format!("return 308 {}/$is_args$args;", r.path)],
            ));
            paths.extend(proxy_location(&target, None, &r.path)?);
        }
    }
    Ok((paths, root))
}

fn upstream_target(d: &Domain, settings: &ServerSettings, e: &EdgeExtras) -> Result<ProxyTarget> {
    let u = site_upstream(d, settings)?;
    let tls = u.scheme == "https";
    let options = if d.site_type == SiteType::Proxy {
        d.proxy.as_ref().map(assert_proxy_options).transpose()?
    } else {
        None
    };
    if u.host_kind == UpstreamHostKind::Ip {
        let url = if !u.path.is_empty() && !u.path.ends_with('/') {
            format!("{}/", u.url)
        } else {
            u.url
        };
        return Ok(ProxyTarget {
            url,
            tls,
            pre: Vec::new(),
            options,
            host: None,
            ssl_name: None,
        });
    }
    let raw_res = e.resolvers.as_deref().unwrap_or(&[]);
    let mut resolvers = Vec::with_capacity(raw_res.len());
    for r in raw_res {
        let formatted = format_cidr(parse_cidr_strict(r, "resolver")?);
        if formatted.contains('/') {
            return Err(invalid(
                "upstream",
                d.upstream.as_deref().unwrap_or(""),
                "hostname upstreams need edge.resolvers (plain IP addresses)",
            ));
        }
        resolvers.push(if formatted.contains(':') {
            format!("[{formatted}]")
        } else {
            formatted
        });
    }
    if resolvers.is_empty() {
        return Err(invalid(
            "upstream",
            d.upstream.as_deref().unwrap_or(""),
            "hostname upstreams need edge.resolvers (plain IP addresses)",
        ));
    }
    let base = format!(
        "{}://{}:{}{}",
        u.scheme,
        u.host_literal,
        u.port,
        u.path.trim_end_matches('/')
    );
    Ok(ProxyTarget {
        url: format!("{base}$request_uri"),
        tls,
        pre: vec![
            format!("resolver {} valid=300s;", resolvers.join(" ")),
            "resolver_timeout 5s;".to_string(),
        ],
        options,
        host: None,
        ssl_name: None,
    })
}

fn site_compression_lines(choice: Option<&SiteCompression>) -> Vec<String> {
    let Some(c) = choice else {
        return Vec::new();
    };
    match c.mode {
        CompressionMode::Disabled => vec!["gzip off;".to_string()],
        CompressionMode::All => vec!["gzip on;".to_string(), "gzip_types *;".to_string()],
        CompressionMode::Types => {
            let types: Vec<&str> = c
                .types
                .iter()
                .map(String::as_str)
                .filter(|t| *t != "text/html")
                .collect();
            let mut out = vec!["gzip on;".to_string()];
            if !types.is_empty() {
                out.push(format!("gzip_types {};", types.join(" ")));
            }
            out
        }
    }
}

fn site_stopped_locations(account: &Account, domain: &Domain) -> Result<Option<Vec<String>>> {
    let Some(msg) = domain
        .site
        .as_ref()
        .and_then(|s| s.stopped_message.as_deref())
    else {
        return Ok(None);
    };
    if account.status != AccountStatus::Active {
        return Ok(None);
    }
    assert_site_options(&SiteOptions {
        stopped_message: Some(msg.to_owned()),
        ..Default::default()
    })?;
    let page = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><title>This website is stopped</title></head><body><h1>This website is stopped</h1><p dir=\"auto\">{}</p></body></html>",
        page_text_escape(msg)
    );
    Ok(Some(nginx_block(
        "location /",
        &[
            "default_type text/html;".to_string(),
            "add_header Cache-Control \"no-store\" always;".to_string(),
            "add_header Retry-After 3600 always;".to_string(),
            format!("return 503 {};", nginx_quote(&page, "stopped page")?),
        ],
    )))
}

fn dav_well_known_locations(served: &[String], names: &[String]) -> Vec<String> {
    if let Some(name) = names.iter().find(|n| served.contains(n)) {
        vec![
            format!("location = /.well-known/caldav {{ return 301 https://{name}:2080/; }}"),
            format!("location = /.well-known/carddav {{ return 301 https://{name}:2080/; }}"),
        ]
    } else {
        Vec::new()
    }
}

fn panel_redirect_locations(redirects: &[PanelRedirect]) -> Result<Vec<String>> {
    static ORIGIN_RE: OnceLock<Regex> = OnceLock::new();
    let ore = ORIGIN_RE
        .get_or_init(|| Regex::new(r"^https://[a-z0-9.-]{1,253}(?::[0-9]{1,5})?$").unwrap());
    let mut out = Vec::new();
    for r in redirects {
        if !ore.is_match(&r.origin) {
            return Err(invalid(
                "panel redirect origin",
                &r.origin,
                "must be an https origin",
            ));
        }
        out.extend(nginx_block(
            &format!("location = {}", r.path),
            &[format!(
                "return 302 {};",
                nginx_quote(&format!("{}/", r.origin), "nginx value")?
            )],
        ));
    }
    Ok(out)
}

fn site_body(
    g: &SiteGroup,
    account: &AccountRenderExt,
    settings: &ServerSettings,
    e: &EdgeExtras,
    opts: &NginxSiteOptions,
    backend: &str,
    to_https: bool,
) -> Result<Vec<String>> {
    let mode = site_mode(&account.account, &g.main, opts.now_ms);
    let mut body = site_compression_lines(opts.compression.as_ref());
    body.extend(acme_location());
    if !opts.own_mail_documents.contains(&g.main.name) {
        let asked: Vec<_> = std::iter::once(&g.main)
            .chain(&g.aliases)
            .filter_map(|d| Some((&*d.name, &*d.name, opts.mail_autoconfig.get(&d.name)?)))
            .collect();
        body.extend(mail_autoconfig_locations(
            "/.well-known/autoconfig/mail/config-v1.1.xml",
            &asked,
        )?);
    }
    let mut all_names = vec![g.main.name.clone()];
    all_names.extend(g.aliases.iter().map(|a| a.name.clone()));
    body.extend(dav_well_known_locations(&opts.cal_dav_names, &all_names));

    if mode == SiteMode::Suspended {
        if let Some(moved_to) = opts
            .account_edge
            .as_ref()
            .and_then(|ae| ae.moved_to.as_deref())
        {
            let parsed = parse_cidr_strict(moved_to, "moved account address")?;
            if parsed.version != crate::validate::IpVersion::V4 || parsed.prefix != 32 {
                return Err(invalid(
                    "moved account address",
                    moved_to,
                    "must be one IPv4 address",
                ));
            }
            let target = ProxyTarget {
                url: format!("https://{}", format_cidr(parsed)),
                tls: true,
                pre: vec!["proxy_ssl_name $host;".to_string()],
                options: None,
                host: None,
                ssl_name: None,
            };
            body.extend(proxy_location(&target, None, "/")?);
            return Ok(body);
        }
        if let Some(stopped) = site_stopped_locations(&account.account, &g.main)? {
            body.extend(stopped);
        } else {
            body.extend(suspended_locations(opts.page_scope.as_deref())?);
        }
        return Ok(body);
    }

    if opts.account_edge.as_ref().is_some_and(|ae| ae.arriving) {
        body.extend(arriving_lines()?);
    }

    if account.bandwidth_limited_month.is_some() {
        body.extend(bandwidth_limit_locations()?);
        return Ok(body);
    }

    if g.main.kind == DomainKind::Primary
        && g.main.site_type == SiteType::Php
        && g.main.php.handler == xpanel_core::PhpHandler::Fpm
        && g.main.redirect.is_none()
    {
        body.extend(account_probe_nginx_location(&account.account)?);
    }

    if mode == SiteMode::Redirect
        && let Some(redir) = &g.main.redirect
    {
        let to = if redir.keep_path {
            // `$request_uri` is the path and query asked for; the target itself holds no `$`.
            let quoted = nginx_quote(redir.to.trim_end_matches('/'), "nginx value")?;
            let scheme = if redir.to.starts_with("//") {
                "$scheme:"
            } else {
                ""
            };
            format!("\"{scheme}{}$request_uri\"", &quoted[1..quoted.len() - 1])
        } else {
            nginx_quote(&redir.to, "nginx value")?
        };
        body.extend(nginx_block(
            "location /",
            &[format!("return {} {to};", redir.code)],
        ));
        return Ok(body);
    }

    body.extend(panel_redirect_locations(&opts.panel_redirects)?);
    if to_https {
        body.extend(nginx_block(
            "location /",
            &["return 301 https://$host$request_uri;".to_string()],
        ));
        return Ok(body);
    }
    if g.main.site_type == SiteType::Php {
        body.extend(site_sign_in_location());
    }

    let plain = SiteResponses::default();
    let site = opts.responses.get(&g.main.name).unwrap_or(&plain);
    let cache = (opts.cache != Some(false)).then_some(site);
    let routes = opts
        .app_routes
        .get(&g.main.name)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let (mut app_paths, mut app_root) = app_locations(routes)?;

    // Apply proxy rules for this site if any
    if let Some(rules) = opts.proxy_rules.get(&g.main.name) {
        let taken: BTreeSet<String> = body
            .iter()
            .chain(app_paths.iter())
            .map(|l| l.trim().to_string())
            .collect();
        for rule in rules {
            let p_target = proxy_rule_target(rule, settings, e, &opts.loopback_port_sockets);
            match p_target {
                Ok(t) => {
                    let h1 = format!("location = {} {{", rule.path);
                    let h2 = format!("location ^~ {}/ {{", rule.path);
                    if rule.path == "/" {
                        if app_root.is_some() {
                            app_paths.push(format!(
                                "# proxy rule skipped: {} (path already served)",
                                rule.path
                            ));
                        } else {
                            app_root = Some(proxy_location(&t, cache, "/")?);
                        }
                    } else if taken.contains(&h1) || taken.contains(&h2) {
                        app_paths.push(format!(
                            "# proxy rule skipped: {} (path already served)",
                            rule.path
                        ));
                    } else {
                        app_paths.extend(nginx_block(
                            &format!("location = {}", rule.path),
                            &[format!("return 308 {}/$is_args$args;", rule.path)],
                        ));
                        app_paths.extend(proxy_location(&t, cache, &rule.path)?);
                    }
                }
                Err(_) => {
                    app_paths.push(format!("# proxy rule skipped: {}", rule.path));
                }
            }
        }
    }

    if let Some(root) = app_root {
        body.extend(app_paths);
        body.extend(root);
        return Ok(body);
    }

    if mode == SiteMode::Upstream {
        let target = upstream_target(&g.main, settings, e)?;
        body.extend(app_paths);
        body.extend(proxy_location(&target, cache, "/")?);
        return Ok(body);
    }

    let backend_target = ProxyTarget {
        url: backend.to_string(),
        tls: false,
        pre: Vec::new(),
        options: None,
        host: None,
        ssl_name: None,
    };
    body.extend(app_paths);
    // A folder's hidden files (`.env`, `.git/`) are the site's own and no page of it.
    body.push("location ~ /\\.(?!well-known(?:/|$)) { return 404; }".to_string());
    body.extend(proxy_location(&backend_target, cache, "/")?);
    Ok(body)
}

/// The checks a proxy rule passes on this server: its path, a target without a path or a
/// forbidden address, and none of `panel_ports` (panel and web backend) or the management ports.
pub fn check_proxy_rule(rule: &ProxyRule, panel_ports: &[u16]) -> Result<Upstream> {
    static RULE_PATH_RE: OnceLock<Regex> = OnceLock::new();
    let rpre = RULE_PATH_RE.get_or_init(|| {
        Regex::new(r"^/(?:[a-z0-9][a-z0-9._-]{0,62}(?:/[a-z0-9][a-z0-9._-]{0,62}){0,3})?$").unwrap()
    });
    if !rpre.is_match(&rule.path) {
        return Err(invalid("proxy rule path", &rule.path, "invalid"));
    }
    let upstream = parse_upstream(&rule.target, "proxy rule target")?;
    if !upstream.path.is_empty() || upstream.address_class == UpstreamAddressClass::Forbidden {
        return Err(invalid("proxy rule target", &rule.target, "forbidden"));
    }
    if panel_ports.contains(&upstream.port)
        || MANAGEMENT_PUBLIC_PORTS.contains(&upstream.port)
        || MANAGEMENT_BACKEND_PORTS.contains(&upstream.port)
    {
        return Err(invalid("proxy rule target", &rule.target, "panel port"));
    }
    Ok(upstream)
}

fn proxy_rule_target(
    rule: &ProxyRule,
    settings: &ServerSettings,
    e: &EdgeExtras,
    loopback_port_sockets: &BTreeMap<u16, String>,
) -> Result<ProxyTarget> {
    let upstream = check_proxy_rule(
        rule,
        &[
            settings.panel_port,
            assert_backend_port(settings)?,
            settings.backend_tls_port,
        ],
    )?;
    let options = Some(assert_proxy_options(&rule.options)?);
    let tls = upstream.scheme == "https";
    if upstream.address_class == UpstreamAddressClass::Loopback {
        static APP_SOCK_RE: OnceLock<Regex> = OnceLock::new();
        let sre = APP_SOCK_RE.get_or_init(|| {
            Regex::new(r"^/run/xpanel-app-proxy/[a-z][a-z0-9]{0,15}-[a-z0-9][a-z0-9-]{0,31}\.sock$")
                .unwrap()
        });
        if upstream.scheme != "http" {
            return Err(invalid("proxy rule target", &rule.target, "loopback"));
        }
        let sock = loopback_port_sockets
            .get(&upstream.port)
            .filter(|s| sre.is_match(s))
            .ok_or_else(|| invalid("proxy rule target", &rule.target, "loopback"))?;
        return Ok(ProxyTarget {
            url: format!("http://unix:{sock}:"),
            tls: false,
            pre: Vec::new(),
            options,
            host: None,
            ssl_name: None,
        });
    }
    if upstream.host_kind == UpstreamHostKind::Ip {
        return Ok(ProxyTarget {
            url: upstream.url,
            tls,
            pre: Vec::new(),
            options,
            host: None,
            ssl_name: None,
        });
    }
    if let Some(pinned) = &rule.pinned_address {
        if classify_ip(pinned) != crate::validate::AddressClass::Public {
            return Err(invalid("pinnedAddress", pinned, "forbidden_range"));
        }
        let ip_lit = if pinned.contains(':') {
            format!("[{pinned}]")
        } else {
            pinned.clone()
        };
        let default_port = if tls { 443 } else { 80 };
        let url = format!("{}://{}:{}", upstream.scheme, ip_lit, upstream.port);
        let upstream_host = if upstream.port == default_port {
            upstream.host.clone()
        } else {
            format!("{}:{}", upstream.host, upstream.port)
        };
        let host = if options
            .as_ref()
            .is_some_and(|o| o.host_header == HostHeaderMode::Upstream)
        {
            Some(upstream_host)
        } else {
            None
        };
        let ssl_name = if tls { Some(upstream.host) } else { None };
        return Ok(ProxyTarget {
            url,
            tls,
            pre: Vec::new(),
            options,
            host,
            ssl_name,
        });
    }
    let raw_res = e.resolvers.as_deref().unwrap_or(&[]);
    let mut resolvers = Vec::new();
    for r in raw_res {
        let formatted = format_cidr(parse_cidr_strict(r, "resolver")?);
        if formatted.contains('/') {
            return Err(invalid("resolver", r, "must be plain IP"));
        }
        resolvers.push(if formatted.contains(':') {
            format!("[{formatted}]")
        } else {
            formatted
        });
    }
    if resolvers.is_empty() {
        return Err(invalid("proxy rule", &rule.target, "resolver_unavailable"));
    }
    Ok(ProxyTarget {
        url: format!("{}$request_uri", upstream.url),
        tls,
        pre: vec![
            format!("resolver {} valid=300s;", resolvers.join(" ")),
            "resolver_timeout 5s;".to_string(),
        ],
        options,
        host: None,
        ssl_name: None,
    })
}

/// Server blocks of one standalone proxy project: the names of it no site or earlier project
/// already serves, the account's suspended and bandwidth pages like its sites, then the project's
/// rules, with 404 for a path no rule answers. A host name target must carry the address it was
/// pinned to when saved, so nginx never resolves it; a rule the server no longer admits is left
/// out with a comment, as on a site. A project with a name another account or the server owns
/// is left out whole with a comment, and only the account's own certificates serve it.
fn render_proxy_project(
    project: &crate::proxy_projects::ProxyProject,
    account: &AccountRenderExt,
    settings: &ServerSettings,
    e: &EdgeExtras,
    opts: &NginxSiteOptions,
    certs: &[Certificate],
    claimed: &mut BTreeSet<String>,
) -> Result<Vec<String>> {
    let acc = &account.account;
    if let Some(taken) = project
        .domains
        .iter()
        .find(|d| opts.name_owners.taken_from(d, &acc.id))
    {
        let taken = assert_domain_name(taken, "proxy project domain")?;
        return Ok(vec![format!(
            "# proxy project skipped: {taken} (name_owned_elsewhere)"
        )]);
    }
    let mut names = Vec::new();
    for raw in &project.domains {
        let name = assert_domain_name(raw, "proxy project domain")?;
        if claimed.insert(name.clone()) {
            names.push(name);
        }
    }
    let Some(primary) = names.first() else {
        return Ok(Vec::new());
    };
    let bind = BindSpec {
        v4: opts
            .dedicated_addresses
            .contains(&acc.ipv4)
            .then(|| acc.ipv4.clone()),
        v6: acc
            .ipv6
            .clone()
            .filter(|a| opts.dedicated_addresses.contains(a)),
        default4: false,
        default6: false,
    };
    let mut body = vec![
        if project.gzip {
            "gzip on;"
        } else {
            "gzip off;"
        }
        .to_string(),
    ];
    body.extend(acme_location());
    if opts.account_edge.as_ref().is_some_and(|ae| ae.arriving) {
        body.extend(arriving_lines()?);
    }
    if acc.status != AccountStatus::Active {
        body.extend(suspended_locations(opts.page_scope.as_deref())?);
    } else if account.bandwidth_limited_month.is_some() {
        body.extend(bandwidth_limit_locations()?);
    } else {
        let mut root = None;
        let plain = SiteResponses::default();
        let cache = project.cache.then_some(&plain);
        for rule in &project.rules {
            let unpinned = rule.pinned_address.is_none()
                && parse_upstream(&rule.target, "proxy rule target")
                    .is_ok_and(|u| u.host_kind == UpstreamHostKind::Name);
            let site_rule = ProxyRule {
                path: rule.path.clone(),
                target: rule.target.clone(),
                options: rule.options(),
                pinned_address: rule.pinned_address.clone(),
            };
            let target = if unpinned {
                None
            } else {
                proxy_rule_target(&site_rule, settings, e, &opts.loopback_port_sockets).ok()
            };
            let Some(target) = target else {
                let why = if unpinned {
                    "unpinned_hostname"
                } else {
                    "refused"
                };
                body.push(format!("# proxy rule skipped: {} ({why})", rule.path));
                continue;
            };
            if rule.path == "/" {
                root = Some(proxy_location(&target, cache, "/")?);
            } else {
                body.extend(nginx_block(
                    &format!("location = {}", rule.path),
                    &[format!("return 308 {}/$is_args$args;", rule.path)],
                ));
                body.extend(proxy_location(&target, cache, &rule.path)?);
            }
        }
        body.extend(
            root.unwrap_or_else(|| nginx_block("location /", &["return 404;".to_string()])),
        );
    }
    let mut head = vec![
        format!("server_name {};", names.join(" ")),
        format!(
            "access_log {} xpanel_metrics;",
            account_logs::nginx_access_log(&acc.username, primary)?
        ),
        format!(
            "error_log {} warn;",
            account_logs::nginx_error_log(&acc.username, primary)?
        ),
    ];
    // The attack rules read the requests of sites alone: a proxied program has its own forms.
    head.extend(render_waf_site(primary, None, false, e.waf.as_ref())?.server);
    head.extend(render_account_edge_server(
        opts.account_edge.as_ref(),
        project.cache,
    )?);
    let label: String = project
        .name
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let mut out = vec![format!("# proxy project {label} ({primary})")];
    let mut plain = listen_lines(80, e, "", Some(&bind));
    plain.extend(head.iter().cloned());
    plain.extend(body.iter().cloned());
    out.extend(nginx_block("server", &plain));
    if project.ssl.enabled {
        let mut own = certs
            .iter()
            .filter(|c| c.account_id.as_deref() == Some(acc.id.as_str()));
        let cert = match &project.ssl.certificate_id {
            Some(id) => own.find(|c| &c.id == id),
            None => own.find(|c| names.iter().all(|n| cert_covers(c, n))),
        };
        if let Some(cert) = cert {
            let (cert_f, key_f) = cert_paths(&cert.id)?;
            let mut tls = listen_lines(443, e, "", Some(&bind));
            tls.extend(head);
            tls.push(format!("ssl_certificate {cert_f};"));
            tls.push(format!("ssl_certificate_key {key_f};"));
            tls.extend(body);
            out.extend(nginx_block("server", &tls));
        }
    }
    Ok(out)
}

struct NamePart<'a> {
    cert: Option<&'a Certificate>,
    names: Vec<String>,
}

fn partition_by_cert<'a>(g: &SiteGroup, certs: &'a [Certificate]) -> Vec<NamePart<'a>> {
    let mut parts: Vec<NamePart<'a>> = Vec::new();
    for name in g.names.iter().chain(g.wildcards.iter()) {
        let owner = g.owners.get(name).unwrap_or(&g.main);
        let cert = cert_for_name(name, owner, &g.main, certs);
        let cid = cert.map(|c| c.id.as_str());
        if let Some(p) = parts
            .iter_mut()
            .find(|p| p.cert.map(|c| c.id.as_str()) == cid)
        {
            p.names.push(name.clone());
        } else {
            parts.push(NamePart {
                cert,
                names: vec![name.clone()],
            });
        }
    }
    parts
}

/// The site that answers the policy for incoming mail of `domain` (RFC 8461 3.2), and nothing else.
fn mail_policy_site(
    domain: &str,
    name: &str,
    tls: &MailTls,
    policy: &crate::mta_sts::Policy,
    listen: Vec<String>,
) -> Result<String> {
    let mut server = listen;
    server.extend([
        format!("server_name {};", normalize_hostname(name, "host name")?),
        format!("ssl_certificate {};", tls.cert_file),
        format!("ssl_certificate_key {};", tls.key_file),
        "access_log off;".to_string(),
    ]);
    // nginx reads the escapes of a line end inside the quotes.
    let text = policy.text().replace("\r\n", "\\r\\n");
    server.extend(nginx_block(
        &format!("location = {}", crate::mta_sts::PATH),
        &[
            "default_type text/plain;".to_string(),
            format!("return 200 \"{text}\";"),
        ],
    ));
    server.extend(nginx_block("location /", &["return 404;".to_string()]));
    Ok(format!(
        "# policy for incoming mail of {domain}\n{}",
        nginx_block("server", &server).join("\n")
    ))
}

pub fn render_nginx_site(
    account: &AccountRenderExt,
    domains: &[Domain],
    settings: &ServerSettings,
    certs_input: &[Certificate],
    opts: &NginxSiteOptions,
) -> Result<String> {
    let groups = group_sites_at(
        &account.account,
        domains,
        opts.now_ms.unwrap_or_else(now_epoch_millis),
    )?;
    let bind_of = |g: &SiteGroup| -> (Option<String>, Option<String>) {
        let (v4, v6) = resolve_domain_effective_ips(&g.main, &account.account);
        (
            opts.dedicated_addresses.contains(&v4).then_some(v4),
            v6.filter(|a| opts.dedicated_addresses.contains(a)),
        )
    };
    let mut sorted_indices: Vec<usize> = (0..groups.len()).collect();
    sorted_indices.sort_by_key(|&i| {
        if groups[i].main.kind == DomainKind::Primary {
            0
        } else {
            1
        }
    });

    // Where the server refuses HTTPS for a name it does not know, it does so without a certificate.
    let refuse_https = settings
        .default_site
        .as_ref()
        .is_some_and(|p| p.refuse_https);
    let mut addr_owner: BTreeMap<String, usize> = BTreeMap::new();
    for idx in sorted_indices {
        let (v4, v6) = bind_of(&groups[idx]);
        if let Some(a) = v4 {
            addr_owner.entry(a).or_insert(idx);
        }
        if let Some(a) = v6 {
            addr_owner.entry(a).or_insert(idx);
        }
    }
    let mut claimed: BTreeSet<String> = BTreeSet::new();
    let mut make_bind = |idx: usize, port: u16| -> BindSpec {
        let (v4, v6) = bind_of(&groups[idx]);
        let mut take = |addr: &Option<String>| -> bool {
            let Some(a) = addr else {
                return false;
            };
            if addr_owner.get(a).copied() != Some(idx) {
                return false;
            }
            claimed.insert(format!("{a} {port}"))
        };
        let default4 = take(&v4);
        let default6 = take(&v6);
        BindSpec {
            v4,
            v6,
            default4,
            default6,
        }
    };

    let e = opts.edge.as_ref().cloned().unwrap_or_default();
    let backend = format!("http://127.0.0.1:{}", assert_backend_port(settings)?);
    let certs: Vec<Certificate> = certs_input
        .iter()
        .filter(|c| c.account_id.is_none() || c.account_id.as_deref() == Some(&account.account.id))
        .cloned()
        .collect();
    let cache = opts.cache != Some(false);

    let mut parts = Vec::new();
    for (idx, g) in groups.iter().enumerate() {
        let name = &g.main.name;
        let mut blocks = || -> Result<Vec<String>> {
            let waf = render_waf_site(
                name,
                opts.waf.get(name),
                e.modsecurity.is_some(),
                e.waf.as_ref(),
            )?;
            let serving = site_mode(&account.account, &g.main, opts.now_ms) != SiteMode::Suspended;
            let mut site = render_site_edge(&g.main, serving)?;
            if let Some(responses) = opts.responses.get(name).filter(|_| serving) {
                site.server.extend(site_response_lines(responses)?);
            }
            let acc_edge = render_account_edge_server(opts.account_edge.as_ref(), cache)?;
            let acc_log = account_logs::nginx_access_log(&account.account.username, name)?;
            let err_log = account_logs::nginx_error_log(&account.account.username, name)?;

            let head = |names: &[String]| -> Vec<String> {
                let mut h = vec![
                    format!("server_name {};", names.join(" ")),
                    format!("access_log {acc_log} {};", site.log_format),
                    format!("error_log {err_log} warn;"),
                ];
                h.extend(waf.server.clone());
                if opts.waf.get(name).is_some_and(|p| p.guard_cookies) {
                    h.extend(cookie_guard_lines(g.main.force_https == Some(true)));
                }
                h.extend(site.server.clone());
                h.extend(acc_edge.clone());
                h
            };

            let cert_parts = partition_by_cert(g, &certs);
            // nginx reads a comment into the same 4096 bytes as a value: a list has no place in one.
            let mut out = vec![format!("# site {name}")];
            out.extend(waf.http);
            out.extend(site.http);

            if g.main.force_https == Some(true) {
                let tls_names: Vec<String> = cert_parts
                    .iter()
                    .filter(|p| p.cert.is_some())
                    .flat_map(|p| p.names.iter().cloned())
                    .collect();
                let plain_names: Vec<String> = cert_parts
                    .iter()
                    .filter(|p| p.cert.is_none())
                    .flat_map(|p| p.names.iter().cloned())
                    .collect();
                if !tls_names.is_empty() {
                    let b80 = make_bind(idx, 80);
                    let mut srv = listen_lines(80, &e, "", Some(&b80));
                    srv.extend(head(&tls_names));
                    srv.extend(site_body(g, account, settings, &e, opts, &backend, true)?);
                    out.extend(nginx_block("server", &srv));
                }
                if !plain_names.is_empty() {
                    let b80 = make_bind(idx, 80);
                    let mut srv = listen_lines(80, &e, "", Some(&b80));
                    srv.extend(head(&plain_names));
                    srv.extend(site_body(g, account, settings, &e, opts, &backend, false)?);
                    out.extend(nginx_block("server", &srv));
                }
            } else {
                let all_names: Vec<String> =
                    g.names.iter().chain(g.wildcards.iter()).cloned().collect();
                let b80 = make_bind(idx, 80);
                let mut srv = listen_lines(80, &e, "", Some(&b80));
                srv.extend(head(&all_names));
                srv.extend(site_body(g, account, settings, &e, opts, &backend, false)?);
                out.extend(nginx_block("server", &srv));
            }

            // A name no certificate covers answers with the server's own: a browser warns, and a proxy
            // in front of the server, or an address saved as HTTPS, still reaches the site.
            for p in &cert_parts {
                let (cert_f, key_f) = match p.cert {
                    Some(cert) => cert_paths(&cert.id)?,
                    None if refuse_https => continue,
                    None => (DEFAULT_TLS_CERT.to_string(), DEFAULT_TLS_KEY.to_string()),
                };
                let b443 = make_bind(idx, 443);
                let mut srv = listen_lines(443, &e, "", Some(&b443));
                srv.extend(head(&p.names));
                srv.push(format!("ssl_certificate {cert_f};"));
                srv.push(format!("ssl_certificate_key {key_f};"));
                srv.extend(site_body(g, account, settings, &e, opts, &backend, false)?);
                out.extend(nginx_block("server", &srv));
            }

            for d in std::iter::once(&g.main).chain(g.aliases.iter()) {
                if let Some(cid) = &d.certificate_id
                    && !certs.iter().any(|c| &c.id == cid)
                {
                    out.push(format!(
                            "# tls: certificate {cid} of {} was not supplied; names without a covering certificate answer with the server's own",
                            d.name
                        ));
                }
            }
            Ok(out)
        };
        parts.push(blocks().map_err(|e| of_site(name, e))?.join("\n"));
    }

    let mut claimed = opts.claimed_names.clone();
    claimed.extend(
        groups
            .iter()
            .flat_map(|g| g.names.iter().chain(g.wildcards.iter()))
            .map(|n| n.to_ascii_lowercase()),
    );
    for project in &opts.proxy_projects {
        let rendered =
            render_proxy_project(project, account, settings, &e, opts, &certs, &mut claimed)?;
        if !rendered.is_empty() {
            parts.push(rendered.join("\n"));
        }
    }

    for g in &groups {
        let (v4, v6) = bind_of(g);
        let bind = BindSpec {
            v4,
            v6,
            default4: false,
            default6: false,
        };
        for d in std::iter::once(&g.main).chain(&g.aliases) {
            let host = crate::mail_domains::policy_host(&d.name);
            let served = opts.mail_policies.iter().filter(|(name, ..)| *name == host);
            for (name, tls, policy) in served {
                let listen = listen_lines(443, &e, "", Some(&bind));
                parts.push(mail_policy_site(&d.name, name, tls, policy, listen)?);
            }
            let Some(settings) = opts.mail_autoconfig.get(&d.name) else {
                continue;
            };
            for (name, tls) in &settings.names {
                let mut body = vec![
                    format!("server_name {};", normalize_hostname(name, "host name")?),
                    "access_log off;".to_string(),
                ];
                body.extend(mail_autoconfig_locations(
                    "/mail/config-v1.1.xml",
                    &[(name, &d.name, settings)],
                )?);
                body.extend(nginx_block("location /", &["return 404;".to_string()]));
                let mut plain = listen_lines(80, &e, "", Some(&bind));
                plain.extend(body.clone());
                let mut out = vec![format!("# mail settings of {}", d.name)];
                out.extend(nginx_block("server", &plain));
                if let Some(tls) = tls {
                    let mut secure = listen_lines(443, &e, "", Some(&bind));
                    secure.push(format!("ssl_certificate {};", tls.cert_file));
                    secure.push(format!("ssl_certificate_key {};", tls.key_file));
                    secure.extend(body);
                    out.extend(nginx_block("server", &secure));
                }
                parts.push(out.join("\n"));
            }
        }
    }

    Ok(format!(
        "# Managed by xPanel: account {}\n\n{}\n",
        account.account.username,
        parts.join("\n\n")
    ))
}

pub fn nginx_site_file(
    account: &AccountRenderExt,
    domains: &[Domain],
    settings: &ServerSettings,
    certs: &[Certificate],
    opts: &NginxSiteOptions,
) -> Result<RenderedFile> {
    let content = render_nginx_site(account, domains, settings, certs, opts)?;
    Ok(RenderedFile {
        path: crate::account_config::nginx_site(&account.account.username),
        content,
        mode: 0o644,
    })
}

/// The one server-scope file that loads every account's server blocks.
pub fn nginx_accounts_include_file(os: &XpanelOsProfile) -> Result<RenderedFile> {
    let dir = assert_safe_abs_path(&os.paths.nginx_vhost_dir, "nginx vhost dir")?;
    Ok(RenderedFile {
        path: format!("{dir}/xpanel-accounts.conf"),
        content: format!(
            "# Managed by xPanel: the server blocks of every account\ninclude {};\n",
            crate::account_config::NGINX_INCLUDE
        ),
        mode: 0o644,
    })
}

pub fn validate_default_site_policy(policy: &DefaultSitePolicy) -> Result<()> {
    match policy.response {
        DefaultSiteResponse::Reject => Ok(()),
        DefaultSiteResponse::Redirect => {
            let target = policy
                .redirect_to
                .as_deref()
                .ok_or_else(|| invalid("default site redirect", "", "redirectTo is required"))?;
            assert_redirect_url(target, "default site redirect")?;
            Ok(())
        }
        DefaultSiteResponse::Site => {
            let site = policy
                .site
                .as_deref()
                .ok_or_else(|| invalid("default site", "", "site is required"))?;
            assert_domain_name(site, "default site")?;
            Ok(())
        }
    }
}

/// While it lies there an in-place conversion runs: a name no site answers yet may be one of the old
/// panel's, so the default site says "later" and not "gone".
pub const CONVERTING_FILE: &str = "/etc/nginx/xpanel-converting";

/// The servers of the old panel's sites that an in-place conversion lays: they say "later" by HTTPS
/// under each site's certificate until the site's own server is there.
pub const CONVERTING_SITES: &str = "/etc/nginx/xpanel-converting.d";

pub fn render_default_site(
    settings: Option<&ServerSettings>,
    cert: Option<&Certificate>,
    excluded_names: &[String],
    edge: Option<&EdgeExtras>,
) -> Result<String> {
    let e = edge.cloned().unwrap_or_default();
    let policy = match settings.and_then(|s| s.default_site.as_ref()) {
        Some(p) => {
            validate_default_site_policy(p)?;
            Some(p)
        }
        None => None,
    };
    let named = match settings {
        Some(s) => Some(assert_domain_name(&s.hostname, "hostname")?),
        None => None,
    };
    let hostname = named.filter(|n| !excluded_names.iter().any(|ex| ex.eq_ignore_ascii_case(n)));
    let refuse_https = policy
        .map(|p| p.refuse_https)
        .unwrap_or_else(|| e.ssl_reject_handshake.unwrap_or(false));
    let tls = if refuse_https && cert.is_none() {
        vec!["ssl_reject_handshake on;".to_string()]
    } else {
        let (cert_f, key_f) = match cert {
            Some(c) => cert_paths(&c.id)?,
            None => (DEFAULT_TLS_CERT.to_string(), DEFAULT_TLS_KEY.to_string()),
        };
        vec![
            format!("ssl_certificate {cert_f};"),
            format!("ssl_certificate_key {key_f};"),
        ]
    };

    let mut body = Vec::new();
    body.extend(listen_lines(80, &e, " default_server", None));
    body.extend(listen_lines(443, &e, " default_server", None));
    let host_suffix = hostname.map(|h| format!(" {h}")).unwrap_or_default();
    body.push(format!("server_name _{host_suffix};"));
    body.extend(tls);
    body.push(format!(
        "access_log {NGINX_DEFAULT_ACCESS_LOG} xpanel_metrics;"
    ));
    body.push("if ($xpanel_waf_deny_ip) { return 403; }".to_string());
    // An empty value sends no header.
    body.push("set $xpanel_retry \"\";".to_string());
    body.push(format!(
        "if (-f {CONVERTING_FILE}) {{ set $xpanel_retry 120; return 503; }}"
    ));
    body.push("add_header Retry-After $xpanel_retry always;".to_string());
    body.extend(acme_location());
    body.push(format!("root {XP_DEFAULT_SITE_DIR};"));
    body.push("error_page 404 /index.html;".to_string());
    body.extend(nginx_block(
        "location = /index.html",
        &["internal;".to_string()],
    ));
    match policy.map(|p| p.response) {
        Some(DefaultSiteResponse::Site) => {
            let s = settings.unwrap();
            let site = policy.unwrap().site.as_deref().unwrap();
            let target = ProxyTarget {
                url: format!("http://127.0.0.1:{}", assert_backend_port(s)?),
                tls: false,
                pre: Vec::new(),
                options: None,
                host: Some(assert_domain_name(site, "default site")?),
                ssl_name: None,
            };
            body.extend(proxy_location(&target, None, "/")?);
        }
        Some(DefaultSiteResponse::Redirect) => {
            let redir = policy.unwrap().redirect_to.as_deref().unwrap();
            body.extend(nginx_block(
                "location /",
                &[format!(
                    "return 302 {};",
                    nginx_quote(redir, "default site redirect")?
                )],
            ));
        }
        _ => {
            body.extend(nginx_block("location /", &["return 404;".to_string()]));
        }
    }

    let mut out = vec!["# Managed by xPanel: default site for unbound names".to_string()];
    out.extend(nginx_block("server", &body));
    Ok(format!("{}\n", out.join("\n")))
}

pub fn default_site_file(
    os: &XpanelOsProfile,
    settings: Option<&ServerSettings>,
    cert: Option<&Certificate>,
    excluded_names: &[String],
    edge: Option<&EdgeExtras>,
) -> Result<RenderedFile> {
    let dir = assert_safe_abs_path(&os.paths.nginx_vhost_dir, "nginx vhost dir")?;
    Ok(RenderedFile {
        path: format!("{dir}/000-xpanel-default.conf"),
        content: render_default_site(settings, cert, excluded_names, edge)?,
        mode: 0o644,
    })
}

#[cfg(test)]
mod pair_tests {
    use super::*;

    #[test]
    fn only_whole_pem_files_of_both_kinds_make_a_pair() {
        let block = |label: &str| format!("-----BEGIN {label}-----\nMAA=\n-----END {label}-----\n");
        let (cert, key) = (block("CERTIFICATE"), block("PRIVATE KEY"));
        assert!(pem_intact(
            &format!("subject: x\n{cert}{cert}"),
            "CERTIFICATE"
        ));
        let ec = format!("{}{}", block("EC PARAMETERS"), block("EC PRIVATE KEY"));
        assert!(pem_intact(&ec, "PRIVATE KEY"));
        let cut = &cert[..cert.len() - 8];
        for damaged in ["", "\0\0\0\0", cut, &format!("{cert}{cut}"), &key] {
            assert!(!pem_intact(damaged, "CERTIFICATE"), "{damaged:?}");
        }
        assert!(!pem_intact(&key.replace("MAA=", "M\0A="), "PRIVATE KEY"));
        assert!(!pair_intact(
            "/nonexistent/fullchain.pem",
            "/nonexistent/privkey.pem"
        ));
    }
}

#[cfg(test)]
mod traffic_limit_tests {
    use super::*;
    use crate::types::WafRateLimit;

    #[test]
    fn nginx_zero_burst_omits_the_argument_and_an_adaptive_queue_does_not_bypass_delay() {
        for (burst, nodelay, suffix) in [
            (0, true, ";"),
            (12, false, " burst=12;"),
            (12, true, " burst=12 nodelay;"),
        ] {
            let policy = WafSitePolicy {
                rate_limit: Some(WafRateLimit {
                    requests: 5,
                    per: RatePer::Second,
                    burst,
                    nodelay: Some(nodelay),
                }),
                ..Default::default()
            };
            let site = render_waf_site("example.test", Some(&policy), false, None).unwrap();
            let id = site_zone_id("example.test");
            assert!(
                site.server
                    .contains(&format!("limit_req zone=xpw_r_{id}{suffix}"))
            );
            assert!(site.http.iter().any(|line| line.contains("rate=5r/s")));
        }
    }
}

#[cfg(test)]
mod site_protection_tests {
    use super::*;

    #[test]
    fn a_mail_policy_is_served_line_by_line_under_its_own_name() {
        let tls = MailTls {
            cert_file: "/c.pem".into(),
            key_file: "/k.pem".into(),
        };
        let policy = crate::mta_sts::Policy {
            mode: crate::mta_sts::Mode::Enforce,
            mx: vec!["mail.example.com".into()],
            max_age: 604_800,
        };
        let listen = vec!["listen 443 ssl;".to_owned()];
        let name = crate::mail_domains::policy_host("example.com");
        let site = mail_policy_site("example.com", &name, &tls, &policy, listen).unwrap();
        for line in [
            "server_name mta-sts.example.com;",
            "location = /.well-known/mta-sts.txt {",
            r#"return 200 "version: STSv1\r\nmode: enforce\r\nmx: mail.example.com\r\nmax_age: 604800\r\n";"#,
            "return 404;",
        ] {
            assert!(site.contains(line), "{line} in {site}");
        }
    }

    #[test]
    fn a_site_that_blocks_ai_crawlers_still_answers_their_robots_txt() {
        let http = render_waf_http(None, None).unwrap();
        assert!(http.contains("GPTBot|ClaudeBot"), "{http}");
        let site = |blocks_ai_crawlers| {
            let policy = WafSitePolicy {
                blocks_ai_crawlers,
                ..Default::default()
            };
            let site = render_waf_site("shop.example", Some(&policy), false, None).unwrap();
            site.server.join("\n")
        };
        let on = site(true);
        let robots = on
            .find("return 200 \"User-agent: *\\nDisallow: /\\n\"")
            .unwrap();
        let page = on.find("set $xpanel_refusal crawler; return 403;").unwrap();
        assert!(robots < page, "{on}");
        assert!(!site(false).contains("crawler"));
    }

    #[test]
    fn one_customer_has_one_file_name_as_nginx_makes_it() {
        for (address, key) in [
            ("192.0.2.9", "192.0.2.9"),
            ("2001:db8::5", "2001:db8::"),
            ("2001:db8:1::5", "2001:db8:1::"),
            ("2001:db8:1:2::5", "2001:db8:1:2:"),
            ("2001:db8:1:2:a:b:c:d", "2001:db8:1:2:"),
            ("::1", "::1"),
        ] {
            assert_eq!(visitor_key(address), key);
        }
    }

    #[test]
    fn a_site_holds_visitors_off_and_answers_only_through_its_front() {
        let policy = WafSitePolicy {
            holds_visitors: true,
            only_through_front: true,
            ..Default::default()
        };
        let lines = |fronts: &[&str]| {
            let server = WafGlobalPolicy {
                fronts: fronts.iter().map(|f| (*f).to_owned()).collect(),
                ..Default::default()
            };
            let site = render_waf_site("shop.test", Some(&policy), false, Some(&server));
            site.unwrap().server.join("\n")
        };
        let text = lines(&["192.0.2.0/24"]);
        assert!(text.contains(
            "if (-f /etc/nginx/xpanel-held/shop.test/$xpanel_visitor) { set $xpanel_refusal held; return 403; }"
        ));
        assert!(text.contains("if ($xpanel_through_front = 0) { set $xpanel_refusal direct;"));
        // Without the networks nobody could come through them.
        assert!(!lines(&[]).contains("xpanel_through_front"));
    }

    #[test]
    fn a_sign_in_cookie_is_kept_from_scripts_and_a_form_token_is_not() {
        let name = Regex::new(&format!("(?i){SIGN_IN_COOKIES}")).unwrap();
        let hash = "0123456789abcdef0123456789abcdef";
        for cookie in [
            "PHPSESSID",
            "laravel_session",
            "connect.sid",
            "ASP.NET_SessionId",
            &format!("wordpress_logged_in_{hash}"),
            &format!("wordpress_sec_{hash}"),
            &format!("SSESS{hash}"),
            hash,
        ] {
            assert!(name.is_match(cookie), "{cookie}");
        }
        for cookie in [
            "XSRF-TOKEN",
            "cart",
            "wp-settings-1",
            "wordpress_test_cookie",
            "lang",
        ] {
            assert!(!name.is_match(cookie), "{cookie}");
        }
        // Without HTTPS on every page a cookie kept from the plain one would end the sign-in.
        assert!(!cookie_guard_lines(false).join("").contains(" secure"));
        let lines = cookie_guard_lines(true);
        assert_eq!(lines.len(), 3);
        // This directive takes ~ alone and never looks at the case; after ~* nginx does not start.
        for line in &lines {
            let name = line.split_whitespace().nth(1).unwrap().trim_matches('"');
            assert!(
                Regex::new(name.strip_prefix('~').unwrap()).is_ok(),
                "{line}"
            );
        }
    }
}

#[cfg(test)]
mod modsecurity_tests {
    use super::*;

    fn settings() -> ModsecuritySettings {
        ModsecuritySettings {
            engine_conf: "/etc/nginx/modsecurity.conf".to_owned(),
            owasp_files: vec!["REQUEST-901.conf".to_owned(), "REQUEST-942.conf".to_owned()],
            rule_engine: ModsecurityRuleEngine::DetectionOnly,
            vendor_files: None,
            custom_rules: None,
        }
    }

    #[test]
    fn the_engine_runs_for_hosted_sites_only() {
        let http = render_waf_http(None, Some(&settings())).unwrap();
        assert!(http.contains(&format!("modsecurity_rules_file {MODSEC_MAIN_PATH};")));
        // The panel's own listeners inherit what stands at the top level.
        assert!(!http.contains("modsecurity on;"));
        let site = |choice, present| {
            let policy = WafSitePolicy {
                modsecurity: choice,
                ..Default::default()
            };
            render_waf_site("a.test", Some(&policy), present, None)
                .unwrap()
                .server
                .contains(&"modsecurity on;".to_owned())
        };
        assert!(site(None, true) && site(Some(true), true));
        assert!(!site(Some(false), true) && !site(None, false));
    }

    #[test]
    fn the_rules_load_in_the_order_the_engine_needs() {
        let text = render_modsecurity_main(&settings()).unwrap().content;
        let at = |part: &str| {
            text.find(part)
                .unwrap_or_else(|| panic!("{part} is missing"))
        };
        assert!(at("id:430100") < at("Include /etc/nginx/modsecurity.conf"));
        assert!(at("Include /etc/nginx/modsecurity.conf") < at("SecRuleEngine DetectionOnly"));
        assert!(at("Include /etc/nginx/modsecurity.conf") < at("SecResponseBodyAccess Off"));
        assert!(at("SecRuleEngine DetectionOnly") < at("crs-setup.conf"));
        assert!(at("crs-setup.conf") < at("/etc/nginx/xpanel-owasp/REQUEST-901.conf"));
        let mut off = settings();
        off.owasp_files.clear();
        let off = render_modsecurity_main(&off).unwrap();
        assert!(!off.content.contains("owasp"));
    }

    #[test]
    fn a_vendor_update_with_the_same_file_names_changes_the_rendered_file() {
        let of = |digest: &str| {
            let file = |name: &str| crate::types::VendorRuleFile {
                vendor: "example".to_owned(),
                archive_sha256: digest.to_owned(),
                file: name.to_owned(),
            };
            let mut settings = settings();
            settings.vendor_files = Some(vec![file("a.conf"), file("b.conf")]);
            render_modsecurity_main(&settings).unwrap().content
        };
        assert_ne!(of("aa"), of("bb"));
        assert_eq!(of("aa").matches("# example aa\n").count(), 1);
    }
}

#[cfg(test)]
mod compression_tests {
    use super::*;

    #[test]
    fn a_site_compression_choice_renders_its_gzip_directives() {
        let lines = |mode, types: &[&str]| {
            site_compression_lines(Some(&SiteCompression {
                mode,
                types: types.iter().map(|t| (*t).to_owned()).collect(),
            }))
        };
        assert!(site_compression_lines(None).is_empty());
        assert_eq!(lines(CompressionMode::Disabled, &[]), ["gzip off;"]);
        assert_eq!(
            lines(CompressionMode::All, &[]),
            ["gzip on;", "gzip_types *;"]
        );
        // text/html is always compressed by Nginx and may not be listed again.
        assert_eq!(
            lines(
                CompressionMode::Types,
                &["text/html", "text/css", "application/json"]
            ),
            ["gzip on;", "gzip_types text/css application/json;"]
        );
    }

    #[test]
    fn outlooks_answer_is_for_this_servers_own_question_and_takes_an_address_in_any_case() {
        let os = crate::profile_for_supported_os(&crate::SupportedOs {
            family: xpanel_core::OsFamily::Debian,
            id: crate::SupportedOsId::Ubuntu,
            version_id: "24.04".to_string(),
            major: 24,
            codename: "noble".to_string(),
        })
        .unwrap();
        let rendered = autodiscover_file(&os);
        for line in [
            "if ($server_addr != 127.0.0.1) { return 404; }",
            "if ($http_x_mail_host !~ \"^[a-z0-9.-]{1,253}$\") { return 400; }",
            "if ($http_x_mail_login !~* \"^[a-z0-9._+-]{1,64}@[a-z0-9.-]{1,253}$\") { return 400; }",
        ] {
            assert!(rendered.content.contains(line), "{line}");
        }
        assert!(!rendered.content.contains("deny all"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_networks_of_a_cdn_are_trusted_and_broader_ones_are_not() {
        let trusts = |cidr: &str| {
            let policy = TrustedProxyPolicy {
                cidrs: vec![cidr.to_owned()],
                ..Default::default()
            };
            parse_trusted_proxy_policy(&policy, &[]).is_ok()
        };
        // Four of the networks Cloudflare publishes, its largest among them.
        for cidr in [
            "104.16.0.0/13",
            "162.158.0.0/15",
            "2a06:98c0::/29",
            "2606:4700::/32",
        ] {
            assert!(trusts(cidr), "{cidr}");
        }
        for cidr in ["104.0.0.0/8", "2a00::/12", "10.0.0.0/8", "192.128.0.0/10"] {
            assert!(!trusts(cidr), "{cidr}");
        }
    }
}
