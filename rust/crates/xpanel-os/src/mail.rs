//! Mail service configuration renderers of the account-home model: the Dovecot conf.d files,
//! the managed Postfix main.cf and master.cf blocks with their outbound IP transports, the Sieve
//! check of staged scripts, and the BoxTrapper and list gate rule documents.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use xpanel_core::Result;

use crate::RenderedFile;
use crate::types::{Certificate, ConfigTest, XpanelOsProfile};
use crate::validate::{
    assert_abs_path, assert_line, canonical_ipv4, canonical_ipv6, normalize_hosted_email,
    normalize_hostname,
};
use crate::web::cert_paths;

// =================================================================================================
// Dovecot conf.d
// =================================================================================================

/// Postmaster of a server without a dotted hostname.
pub const DEFAULT_POSTMASTER: &str = "postmaster@localhost.localdomain";

fn dovecot_conf_d(os: &XpanelOsProfile) -> Result<String> {
    Ok(format!(
        "{}/conf.d",
        assert_abs_path("dovecot dir", &os.paths.dovecot_dir)?
    ))
}

fn root_conf(path: String, content: String) -> RenderedFile {
    RenderedFile {
        path,
        content,
        mode: 0o644,
    }
}

/// One postmaster for LMTP bounces: postmaster@<hostname> for a dotted server hostname.
pub fn mailbox_postmaster(hostname: Option<&str>) -> String {
    let host = hostname.map(str::trim).unwrap_or("");
    if !host.contains('.') || host.contains('@') || host.contains(char::is_whitespace) {
        return DEFAULT_POSTMASTER.to_string();
    }
    normalize_hosted_email(&format!("postmaster@{host}"), "postmaster address")
        .map(|p| p.address)
        .unwrap_or_else(|_| DEFAULT_POSTMASTER.to_string())
}

/// Replaces the distribution's conf.d/10-auth.conf so the stock PAM passdb is gone: Linux account
/// passwords never open IMAP. Passdb and userdb are owned by conf.d/11-xpanel-mailboxes.conf.
/// The passdb fields of a mailbox whose account moved to `ipv4` in a live transfer: the login is
/// checked against the hash the transfer carried here, then passes through to the destination,
/// which holds the same hash. STARTTLS to it accepts any certificate: the destination may not
/// have its own yet at the cutover. The caller gives a validated IPv4 address.
pub fn dovecot_proxy_fields(ipv4: &str) -> String {
    format!(" proxy=y host={ipv4} starttls=any-cert")
}

/// The `transport_maps` entry that relays a moved account's accepted mail straight to the
/// destination's address, so no MX lookup can loop it back here.
pub fn moved_domain_transport(domain: &str, ipv4: &str) -> String {
    format!("{domain}\tsmtp:[{ipv4}]:25")
}

pub fn render_dovecot_auth_conf(os: &XpanelOsProfile) -> Result<RenderedFile> {
    Ok(root_conf(
        format!("{}/10-auth.conf", dovecot_conf_d(os)?),
        "# managed by xPanel: disable the distribution PAM passdb
# Mailbox passdb and userdb are owned by conf.d/11-xpanel-mailboxes.conf.
disable_plaintext_auth = yes
auth_mechanisms = plain login
auth_username_format = %Lu
auth_username_chars = abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ01234567890.-_@\n"
            .to_string(),
    ))
}

/// Single owner of the mailbox passdb and userdb (one passwd file per domain, each line giving the
/// account uid, gid and home), the Postfix SASL socket and LMTP delivery.
pub fn render_dovecot_mailbox_conf(
    os: &XpanelOsProfile,
    postmaster: &str,
    tls: Option<&MailTls>,
) -> Result<RenderedFile> {
    let dovecot_dir = assert_abs_path("dovecot dir", &os.paths.dovecot_dir)?;
    let postmaster = assert_line("postmaster address", postmaster, 254)?;
    let tls = match tls {
        Some(t) => format!(
            "ssl = required\nssl_cert = <{}\nssl_key = <{}\n\n",
            assert_abs_path("TLS certificate", &t.cert_file)?,
            assert_abs_path("TLS key", &t.key_file)?
        ),
        None => String::new(),
    };
    Ok(root_conf(
        format!("{dovecot_dir}/conf.d/11-xpanel-mailboxes.conf"),
        format!(
            "# managed by xPanel: per-domain passwd-file, Postfix SASL, and LMTP delivery
first_valid_uid = 1000
last_valid_uid = 60000
first_valid_gid = 1000
last_valid_gid = 60000
recipient_delimiter = +

{tls}passdb {{
  driver = passwd-file
  args = username_format=%Lu {dovecot_dir}/xpanel/domains/%Ld.passwd
  result_success = return-ok
}}

userdb {{
  driver = passwd-file
  args = username_format=%Lu {dovecot_dir}/xpanel/domains/%Ld.passwd
}}

service auth {{
  unix_listener /var/spool/postfix/private/auth {{
    mode = 0660
    user = postfix
    group = postfix
  }}
}}

service lmtp {{
  vsz_limit = 0
  unix_listener /var/spool/postfix/private/dovecot-lmtp {{
    mode = 0600
    user = postfix
    group = postfix
  }}
}}

protocol lmtp {{
  postmaster_address = {postmaster}
}}\n"
        ),
    ))
}

/// Replaces the distribution's conf.d/15-mailboxes.conf: one inbox namespace (a second one makes
/// doveconf fail) whose special-use folders are created and subscribed on the next access.
pub fn render_dovecot_special_use_conf(os: &XpanelOsProfile) -> Result<RenderedFile> {
    let folders: String = [
        ("Sent", "\\Sent"),
        ("Drafts", "\\Drafts"),
        ("Junk", "\\Junk"),
        ("Trash", "\\Trash"),
        ("Archive", "\\Archive"),
    ]
    .iter()
    .map(|(name, usage)| {
        format!("  mailbox {name} {{\n    auto = subscribe\n    special_use = {usage}\n  }}\n")
    })
    .collect();
    Ok(root_conf(
        format!("{}/15-mailboxes.conf", dovecot_conf_d(os)?),
        format!(
            "# managed by xPanel: special-use folders
# subscribe creates the folder on the next access and subscribes it.
namespace inbox {{\n  separator = .\n  inbox = yes\n{folders}}}\n"
        ),
    ))
}

/// Root-owned before-scripts, one per mailbox: `<dovecot dir>/xpanel/sieve/<domain>/<local>.sieve`.
pub fn mailbox_policy_sieve_dir(os: &XpanelOsProfile) -> Result<String> {
    let dovecot_dir = assert_abs_path("dovecot dir", &os.paths.dovecot_dir)?;
    Ok(format!("{dovecot_dir}/xpanel/sieve"))
}

// Global only: a mailbox's own script cannot name these programs.
const SIEVE_EXECUTE_SETTINGS: &str = "  sieve_plugins = sieve_extprograms
  sieve_global_extensions = +vnd.dovecot.execute
  sieve_execute_bin_dir = /usr/local/sbin/xpanel-sieve-execute
  sieve_execute_input_eol = lf
  sieve_execute_exec_timeout = 30s\n";

/// Pigeonhole settings for LMTP delivery: the mailbox spam policy and BoxTrapper run before the
/// mailbox's own script. `execute` adds the external programs BoxTrapper and list gates call.
/// The sieve plugin itself is loaded for LMTP by conf.d/99-xpanel-quota.conf.
pub fn render_dovecot_sieve_conf(os: &XpanelOsProfile, execute: bool) -> Result<RenderedFile> {
    let sieve_dir = mailbox_policy_sieve_dir(os)?;
    let extra = if execute { SIEVE_EXECUTE_SETTINGS } else { "" };
    Ok(root_conf(
        format!("{}/95-xpanel-sieve.conf", dovecot_conf_d(os)?),
        format!(
            "# managed by xPanel: Sieve during delivery, mailbox spam policy before the mailbox's own filters
plugin {{
  sieve = file:~/mail/%Ld/%Ln/sieve;active=~/mail/%Ld/%Ln/.dovecot.sieve
  sieve_before = {sieve_dir}/%Ld/%Ln.sieve
  sieve_before2 = {sieve_dir}/%Ld/%Ln.boxtrapper.sieve
  sieve_extensions = +vacation-seconds
  sieve_max_script_size = 1M
  sieve_max_actions = 32
  sieve_max_redirects = {MAX_SIEVE_REDIRECTS}
  sieve_vacation_min_period = 1h
{extra}}}\n"
        ),
    ))
}

/// The fts-xapian plugin of the Debian family, then EL. Dovecot refuses a configuration that names
/// a missing plugin, so full text search is rendered only where one of them is installed.
pub const FTS_XAPIAN_PLUGINS: [&str; 2] = [
    "/usr/lib/dovecot/modules/lib21_fts_xapian_plugin.so",
    "/usr/lib64/dovecot/lib21_fts_xapian_plugin.so",
];

/// Full text search through fts-xapian, indexed when a search needs it and never during delivery.
pub fn render_dovecot_fts_conf(os: &XpanelOsProfile) -> Result<RenderedFile> {
    Ok(root_conf(
        format!("{}/96-xpanel-fts.conf", dovecot_conf_d(os)?),
        "# managed by xPanel: full text search
mail_plugins = $mail_plugins fts fts_xapian

plugin {
  fts = xapian
  fts_xapian = partial=3 full=20
  fts_autoindex = no
}\n"
        .to_string(),
    ))
}

/// The count quota, then the per-protocol plugin lists. Dovecot expands `$mail_plugins` inside a
/// protocol filter when it reads that line, so both filters live in this last conf.d file, after
/// every global `mail_plugins` line (quota here, fts in 96): LMTP delivery loads quota and sieve.
pub fn render_dovecot_quota_conf(os: &XpanelOsProfile) -> Result<RenderedFile> {
    Ok(root_conf(
        format!("{}/99-xpanel-quota.conf", dovecot_conf_d(os)?),
        "# managed by xPanel: count quota with virtual sizes, then the plugins of each protocol
mail_plugins = $mail_plugins quota

protocol imap {
  mail_plugins = $mail_plugins imap_quota
}

protocol lmtp {
  mail_plugins = $mail_plugins sieve
}

plugin {
  quota = count:User quota
  quota_vsizes = yes
}\n"
        .to_string(),
    ))
}

// =================================================================================================
// Postfix managed main.cf and master.cf blocks
// =================================================================================================

pub const MANAGED_BLOCK_BEGIN: &str = "# xpanel-managed-begin";
pub const MANAGED_BLOCK_END: &str = "# xpanel-managed-end";

fn managed_block_range(existing: &str) -> Option<(usize, usize)> {
    let start = existing.find(MANAGED_BLOCK_BEGIN)?;
    let mut end = start + existing[start..].find(MANAGED_BLOCK_END)? + MANAGED_BLOCK_END.len();
    if existing[end..].starts_with('\n') {
        end += 1;
    }
    Some((start, end))
}

/// Replaces the one marked region or appends it; repeating it with the same body changes nothing.
pub fn replace_managed_block(existing: &str, body: &str) -> String {
    let block = format!(
        "{MANAGED_BLOCK_BEGIN}\n{}\n{MANAGED_BLOCK_END}\n",
        body.trim_end()
    );
    match managed_block_range(existing) {
        Some((start, end)) => format!("{}{block}{}", &existing[..start], &existing[end..]),
        None if existing.is_empty() || existing.ends_with('\n') => format!("{existing}{block}"),
        None => format!("{existing}\n{block}"),
    }
}

/// Prefix of a main.cf setting outside the block that the block now sets; stripping the block
/// restores it, so postconf never sees the same key twice.
const SHADOWED_PREFIX: &str = "#xpanel-shadowed: ";

/// main.cf merge: the block replaces any earlier setting of the same parameter, including
/// that setting's continuation lines.
pub fn replace_main_cf_block(existing: &str, body: &str) -> String {
    let keys: Vec<&str> = body
        .lines()
        .filter(|l| !l.starts_with(char::is_whitespace) && !l.starts_with('#'))
        .filter_map(|l| l.split_once('=').map(|(k, _)| k.trim()))
        .collect();
    let block = managed_block_range(existing);
    let mut out = String::with_capacity(existing.len());
    let mut shadowing = false;
    let mut offset = 0;
    for line in existing.split_inclusive('\n') {
        let at = offset;
        offset += line.len();
        if let Some((start, end)) = block
            && at >= start
            && at < end
        {
            if at == start {
                out.push_str(MANAGED_BLOCK_BEGIN);
                out.push('\n');
                out.push_str(MANAGED_BLOCK_END);
                out.push('\n');
            }
            continue;
        }
        let line = line.strip_prefix(SHADOWED_PREFIX).unwrap_or(line);
        if !line.starts_with(char::is_whitespace) {
            shadowing = line
                .split_once('=')
                .is_some_and(|(k, _)| !k.starts_with('#') && keys.contains(&k.trim()));
        }
        if shadowing && !line.trim().is_empty() {
            out.push_str(SHADOWED_PREFIX);
        }
        out.push_str(line);
    }
    replace_managed_block(&out, body)
}

/// Removes the marked region after the last mail domain leaves the server, and gives back the
/// settings it had shadowed.
pub fn strip_managed_block(existing: &str) -> String {
    let rest = match managed_block_range(existing) {
        Some((start, end)) => format!("{}{}", &existing[..start], &existing[end..]),
        None => existing.to_string(),
    };
    rest.split_inclusive('\n')
        .map(|l| l.strip_prefix(SHADOWED_PREFIX).unwrap_or(l))
        .collect()
}

/// smtpd certificate pair for the hostname mail clients are given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailTls {
    pub cert_file: String,
    pub key_file: String,
}

/// The file pair of the certificate mail clients get for the server hostname.
pub fn mail_hostname_tls(hostname: &str, certs: &[Certificate], now_ms: i64) -> Option<MailTls> {
    let cert = crate::web::mail_hostname_certificate(hostname, certs, now_ms)?;
    let (cert_file, key_file) = cert_paths(&cert.id).ok()?;
    Some(MailTls {
        cert_file,
        key_file,
    })
}

/// Outbound SMTP source of one sending domain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundRoute {
    pub domain: String,
    pub ipv4: String,
    pub ipv6: Option<String>,
    pub helo: String,
}

/// The sender-dependent transport map, its master.cf transports, and the same transports as
/// lines of the managed master.cf block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundTransports {
    pub sender_map: RenderedFile,
    pub master: RenderedFile,
    pub master_lines: Vec<String>,
}

/// One `xpanel-smtp-<ipv4>` transport per bind address (the first domain sending from it sets
/// its IPv6 address and HELO name), and each domain mapped to its transport.
pub fn render_postfix_outbound_transports(
    os: &XpanelOsProfile,
    routes: &[OutboundRoute],
) -> Result<OutboundTransports> {
    let postfix_dir = assert_abs_path("postfix dir", &os.paths.postfix_dir)?;
    let mut sorted: Vec<&OutboundRoute> = routes.iter().collect();
    sorted.sort_by(|a, b| a.domain.cmp(&b.domain));
    let mut sender_lines =
        vec!["# Generated by xPanel: per-domain outbound SMTP transport map".to_string()];
    let mut transports: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for route in sorted {
        let domain = normalize_hostname(&route.domain, "outbound sending domain")?;
        let ipv4 = canonical_ipv4(&route.ipv4, "outbound bind address")?;
        let name = format!("xpanel-smtp-{}", ipv4.replace('.', "-"));
        sender_lines.push(format!("@{domain}  {name}:"));
        if transports.contains_key(&name) {
            continue;
        }
        let mut lines = vec![
            format!("{name} unix - - y - - smtp"),
            format!("  -o smtp_bind_address={ipv4}"),
        ];
        if let Some(v6) = &route.ipv6 {
            lines.push(format!(
                "  -o smtp_bind_address6={}",
                canonical_ipv6(v6, "outbound bind address")?
            ));
        }
        lines.push(format!(
            "  -o smtp_helo_name={}",
            normalize_hostname(&route.helo, "outbound HELO name")?
        ));
        transports.insert(name, lines);
    }
    let master_lines: Vec<String> = transports.into_values().flatten().collect();
    Ok(OutboundTransports {
        sender_map: root_conf(
            format!("{postfix_dir}/xpanel_sender_transports"),
            format!("{}\n", sender_lines.join("\n")),
        ),
        master: root_conf(
            format!("{postfix_dir}/xpanel_master_outbound.cf"),
            format!(
                "# Generated by xPanel: outbound SMTP transports with dedicated IPv4/IPv6 bind addresses\n{}\n",
                master_lines.join("\n")
            ),
        ),
        master_lines,
    })
}

/// Inputs of the managed Postfix blocks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostfixMailOptions {
    pub hostname: String,
    pub tls: Option<MailTls>,
    pub outbound: Option<OutboundTransports>,
    /// Remote SMTP servers (canonical addresses or networks) exempt from the client limits.
    pub limit_exceptions: Vec<String>,
    /// Saved server mail policy parameters; each replaces the block's own value of its key.
    pub policy: Vec<(String, String)>,
    /// The spam filter's milter, listed after OpenDKIM.
    pub spam_milter: Option<String>,
    /// The certificate every smtpd service presents in place of the hostname certificate.
    pub smtp_tls: Option<MailTls>,
    /// The certificate of the mail-client ports 587 and 465.
    pub submission_tls: Option<MailTls>,
}

const OPENDKIM_MILTER: &str = "local:opendkim/opendkim.sock";

fn postfix_maps_dir(os: &XpanelOsProfile) -> Result<String> {
    Ok(format!(
        "{}/xpanel",
        assert_abs_path("postfix dir", &os.paths.postfix_dir)?
    ))
}

/// main.cf: virtual mailbox maps and LMTP delivery. Port 25 never offers AUTH; sender ownership
/// is enforced on submission. `tls` adds the hostname certificate for every smtpd and `outbound`
/// the sender-dependent transport map.
pub fn local_delivery_main_block(os: &XpanelOsProfile, o: &PostfixMailOptions) -> Result<String> {
    let maps = postfix_maps_dir(os)?;
    let hostname = assert_line("myhostname", &o.hostname, 253)?;
    let milters = match &o.spam_milter {
        Some(m) => format!("{OPENDKIM_MILTER}, {}", assert_line("spam milter", m, 128)?),
        None => OPENDKIM_MILTER.to_string(),
    };
    let mut lines: Vec<(String, String)> = [
        (
            "virtual_mailbox_domains",
            format!("texthash:{maps}/virtual_domains"),
        ),
        (
            "virtual_alias_domains",
            format!("texthash:{maps}/virtual_alias_domains"),
        ),
        (
            "virtual_mailbox_maps",
            format!("texthash:{maps}/virtual_mailboxes"),
        ),
        (
            "virtual_alias_maps",
            format!("texthash:{maps}/virtual_aliases"),
        ),
        (
            "virtual_transport",
            "lmtp:unix:private/dovecot-lmtp".to_string(),
        ),
        ("transport_maps", format!("texthash:{maps}/transport")),
        ("recipient_delimiter", "+".to_string()),
        ("smtpd_sasl_auth_enable", "no".to_string()),
        ("smtpd_sasl_type", "dovecot".to_string()),
        ("smtpd_sasl_path", "private/auth".to_string()),
        (
            "smtpd_sender_login_maps",
            format!("texthash:{maps}/sender_logins"),
        ),
        (
            "smtpd_recipient_restrictions",
            format!("check_recipient_access texthash:{maps}/recipient_access"),
        ),
        ("smtpd_milters", milters.clone()),
        ("non_smtpd_milters", milters),
        ("milter_protocol", "6".to_string()),
        ("milter_default_action", "accept".to_string()),
        ("myhostname", hostname.to_string()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    if let Some(tls) = o.smtp_tls.as_ref().or(o.tls.as_ref()) {
        lines.push((
            "smtpd_tls_cert_file".to_string(),
            assert_abs_path("TLS certificate", &tls.cert_file)?.to_string(),
        ));
        lines.push((
            "smtpd_tls_key_file".to_string(),
            assert_abs_path("TLS key", &tls.key_file)?.to_string(),
        ));
        lines.push(("smtpd_tls_security_level".to_string(), "may".to_string()));
        lines.push(("smtpd_tls_auth_only".to_string(), "yes".to_string()));
    }
    if let Some(outbound) = &o.outbound {
        lines.push((
            "sender_dependent_default_transport_maps".to_string(),
            format!("texthash:{}", outbound.sender_map.path),
        ));
    }
    if !o.limit_exceptions.is_empty() {
        let mut nets = vec!["$mynetworks".to_string()];
        for raw in &o.limit_exceptions {
            let cidr = crate::validate::parse_cidr_strict(raw, "remote SMTP server")?;
            let text = crate::validate::format_cidr(cidr);
            // Postfix reads an IPv6 network as [address]/prefix.
            nets.push(match (cidr.version, text.split_once('/')) {
                (crate::validate::IpVersion::V6, Some((ip, len))) => format!("[{ip}]/{len}"),
                (crate::validate::IpVersion::V6, None) => format!("[{text}]"),
                _ => text,
            });
        }
        lines.push((
            "smtpd_client_event_limit_exceptions".to_string(),
            nets.join(" "),
        ));
    }
    // one line per key, so postconf never warns about an overridden entry
    for (key, value) in &o.policy {
        let value = assert_line(key, value, 4096)?.to_string();
        match lines.iter_mut().find(|(k, _)| k == key) {
            Some(line) => line.1 = value,
            None => lines.push((key.clone(), value)),
        }
    }
    Ok(lines
        .iter()
        .map(|(k, v)| {
            if v.is_empty() {
                format!("{k} =")
            } else {
                format!("{k} = {v}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n"))
}

/// master.cf: with the hostname certificate, public 587 (STARTTLS) and 465 (implicit TLS) for mail
/// clients; without it only loopback 587 for webmail, since clients would be shown the
/// distribution's self-signed certificate. SASL is enabled only on these services, then the
/// outbound transports follow.
pub fn local_submission_master_block(
    os: &XpanelOsProfile,
    o: &PostfixMailOptions,
) -> Result<String> {
    let maps = postfix_maps_dir(os)?;
    let service = |listen: &str, name: &str, level: &str| -> Vec<String> {
        [
            format!("{listen} inet n - n - - smtpd"),
            format!("  -o syslog_name=postfix/{name}"),
            format!("  -o smtpd_tls_security_level={level}"),
            "  -o smtpd_tls_auth_only=yes".to_string(),
            "  -o smtpd_sasl_auth_enable=yes".to_string(),
            "  -o smtpd_sasl_type=dovecot".to_string(),
            "  -o smtpd_sasl_path=private/auth".to_string(),
            format!("  -o smtpd_sender_login_maps=texthash:{maps}/sender_logins"),
            "  -o smtpd_sender_restrictions=reject_sender_login_mismatch".to_string(),
            "  -o smtpd_relay_restrictions=permit_sasl_authenticated,reject".to_string(),
            "  -o smtpd_client_restrictions=permit_sasl_authenticated,reject".to_string(),
        ]
        .into()
    };
    let cert = |l: &mut Vec<String>| -> Result<()> {
        if let Some(tls) = &o.submission_tls {
            l.push(format!(
                "  -o smtpd_tls_cert_file={}",
                assert_abs_path("TLS certificate", &tls.cert_file)?
            ));
            l.push(format!(
                "  -o smtpd_tls_key_file={}",
                assert_abs_path("TLS key", &tls.key_file)?
            ));
        }
        Ok(())
    };
    let mut lines = if o.tls.is_some() || o.smtp_tls.is_some() || o.submission_tls.is_some() {
        let mut l = service("587", "submission", "encrypt");
        cert(&mut l)?;
        l.extend(service("465", "submissions", "encrypt"));
        l.push("  -o smtpd_tls_wrappermode=yes".to_string());
        cert(&mut l)?;
        l
    } else {
        service("127.0.0.1:587", "submission", "may")
    };
    if let Some(outbound) = &o.outbound {
        lines.extend(outbound.master_lines.iter().cloned());
    }
    Ok(lines.join("\n"))
}

// =================================================================================================
// Sieve check, BoxTrapper and list gate rules
// =================================================================================================

pub const MAX_SIEVE_REDIRECTS: usize = 4;

/// Root-only directory holding copies of the staged mailbox scripts; the active scripts live in
/// account-writable trees, so they are never compiled in place as root.
pub const SIEVE_CHECK_DIR: &str = "/var/lib/xpanel/sieve-check";

/// Compiles every script copy in `SIEVE_CHECK_DIR` with Pigeonhole; each binary lands beside
/// its copy, inside the root-only directory.
pub fn sieve_config_test() -> ConfigTest {
    ConfigTest {
        name: "sievec".to_string(),
        argv: vec![
            "/usr/bin/sievec".to_string(),
            "-x".to_string(),
            "+vacation-seconds".to_string(),
            SIEVE_CHECK_DIR.to_string(),
        ],
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxTrapperTemplate {
    pub subject: String,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxTrapperTemplates {
    pub verify: BoxTrapperTemplate,
    pub released: BoxTrapperTemplate,
    pub failed: BoxTrapperTemplate,
    pub deny: BoxTrapperTemplate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxTrapperRules {
    pub mailbox: String,
    pub store: String,
    pub extra_addresses: Vec<String>,
    pub display_name: String,
    pub retention_days: u32,
    pub spam_bypass: Option<i32>,
    pub auto_allow_sent: bool,
    pub allow_by_association: bool,
    pub daily_notices: u32,
    pub templates: BoxTrapperTemplates,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ListPostingAction {
    Hold,
    Reject,
    Discard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ListPostingPolicy {
    Open,
    Members,
    Moderated,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListGateRules {
    pub address: String,
    pub store: String,
    pub members: Vec<String>,
    pub moderators: Vec<String>,
    pub moderated_members: Vec<String>,
    pub posting: ListPostingPolicy,
    pub non_member_action: ListPostingAction,
    pub member_action: ListPostingAction,
    pub accept_senders: Vec<String>,
    pub hold_senders: Vec<String>,
    pub reject_senders: Vec<String>,
    pub discard_senders: Vec<String>,
    pub max_message_kb: u64,
    pub notify_moderators: bool,
    pub notify_sender: bool,
    pub retention_days: u32,
}

pub fn is_valid_autoreply_address(addr: &str) -> bool {
    let Some((local, domain)) = addr.split_once('@') else {
        return false;
    };
    let Some(local_hex) = local.strip_prefix('r') else {
        return false;
    };
    let Some(dom_prefix) = domain.strip_suffix(".autoreply.xpanel.invalid") else {
        return false;
    };
    let Some(dom_hex) = dom_prefix.strip_prefix('a') else {
        return false;
    };
    local_hex.len() == 20
        && local_hex
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        && dom_hex.len() == 16
        && dom_hex
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

// =================================================================================================
// System mail forwards (/etc/aliases)
// =================================================================================================

pub const SYSTEM_MAIL_USERS: [&str; 3] = ["root", "nobody", "xpanel"];
pub const SYSTEM_ALIASES_PATH: &str = "/etc/aliases";
const ALIASES_BEGIN: &str = "# xpanel-system-mail-begin";
const ALIASES_END: &str = "# xpanel-system-mail-end";

fn is_forward_target(user: &str, t: &str) -> bool {
    let username = |v: &str| {
        (1..=16).contains(&v.len())
            && v.as_bytes()[0].is_ascii_lowercase()
            && v.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    };
    let email = t.split_once('@').is_some_and(|(l, d)| {
        (1..=64).contains(&l.len())
            && l.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".!#%&'*+/=?^_`{|}~-".contains(&b))
            && crate::validate::is_domain_name(d)
            && d.bytes().all(|b| !b.is_ascii_uppercase())
    });
    t != user && (email || username(t))
}

/// Validates the forwards of root, nobody and the panel user: an address, a hosting username or
/// null. A chain to root stays allowed, a self-reference never. The error names the user.
pub fn system_mail_forwards(
    v: &serde_json::Value,
) -> std::result::Result<serde_json::Value, String> {
    let o = v
        .as_object()
        .filter(|o| o.len() == 3 && SYSTEM_MAIL_USERS.iter().all(|u| o.contains_key(*u)))
        .ok_or_else(|| "forwards".to_string())?;
    let mut out = serde_json::Map::new();
    for user in SYSTEM_MAIL_USERS {
        match &o[user] {
            serde_json::Value::Null => {}
            serde_json::Value::String(t) if is_forward_target(user, t) => {}
            _ => return Err(user.to_string()),
        }
        out.insert(user.to_string(), o[user].clone());
    }
    Ok(serde_json::Value::Object(out))
}

/// aliases(5) with one managed block for root, nobody and the panel user: their distribution
/// lines are replaced, every other line stays byte for byte, and a user without a forward keeps
/// no line at all.
pub fn render_system_aliases(forwards: &serde_json::Value, previous: Option<&str>) -> RenderedFile {
    let previous = previous.unwrap_or("");
    let outside = match (previous.find(ALIASES_BEGIN), previous.find(ALIASES_END)) {
        (Some(b), Some(e)) if e > b => {
            let mut end = e + ALIASES_END.len();
            if previous[end..].starts_with('\n') {
                end += 1;
            }
            format!("{}{}", &previous[..b], &previous[end..])
        }
        _ => previous.to_string(),
    };
    let kept: Vec<&str> = outside
        .lines()
        .filter(|l| {
            !SYSTEM_MAIL_USERS.iter().any(|u| {
                l.strip_prefix(u)
                    .is_some_and(|r| r.trim_start().starts_with(':'))
            })
        })
        .collect();
    let mut content: String = kept.iter().map(|l| format!("{l}\n")).collect();
    if content.trim().is_empty() {
        content.clear();
    }
    content.push_str(ALIASES_BEGIN);
    content.push('\n');
    for user in SYSTEM_MAIL_USERS {
        if let Some(t) = forwards[user].as_str() {
            content.push_str(&format!("{user}: {t}\n"));
        }
    }
    content.push_str(ALIASES_END);
    content.push('\n');
    root_conf(SYSTEM_ALIASES_PATH.to_string(), content)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_moved_account_relays_mail_and_proxies_logins_to_its_destination() {
        assert_eq!(
            moved_domain_transport("alice.example.test", "192.0.2.10"),
            "alice.example.test\tsmtp:[192.0.2.10]:25"
        );
        assert_eq!(
            dovecot_proxy_fields("192.0.2.10"),
            " proxy=y host=192.0.2.10 starttls=any-cert"
        );
    }

    use super::*;
    use crate::profiles::profile_for_supported_os;
    use crate::time_util::parse_iso_millis;
    use crate::types::CertificateSource;
    use crate::{SupportedOs, SupportedOsId};
    use xpanel_core::OsFamily;

    fn sample_os() -> XpanelOsProfile {
        profile_for_supported_os(&SupportedOs {
            family: OsFamily::Debian,
            id: SupportedOsId::Ubuntu,
            version_id: "24.04".to_string(),
            major: 24,
            codename: "noble".to_string(),
        })
        .unwrap()
    }

    fn cert(id: &str, names: &[&str], source: CertificateSource, not_after: &str) -> Certificate {
        Certificate {
            id: id.to_string(),
            account_id: None,
            names: names.iter().map(|n| n.to_string()).collect(),
            source,
            challenge: None,
            not_after: not_after.to_string(),
            auto_renew: false,
        }
    }

    #[test]
    fn dovecot_conf_files_take_over_the_distribution_paths() {
        let os = sample_os();
        let auth = render_dovecot_auth_conf(&os).unwrap();
        assert_eq!(auth.path, "/etc/dovecot/conf.d/10-auth.conf");
        assert!(auth.content.contains("auth_username_format = %Lu\n"));
        assert!(!auth.content.contains("auth-system.conf.ext"));
        let special = render_dovecot_special_use_conf(&os).unwrap();
        assert_eq!(special.path, "/etc/dovecot/conf.d/15-mailboxes.conf");
        assert_eq!(special.content.matches("namespace inbox {").count(), 1);
        for folder in ["Sent", "Drafts", "Junk", "Trash", "Archive"] {
            assert!(special.content.contains(&format!(
                "  mailbox {folder} {{\n    auto = subscribe\n    special_use = \\{folder}\n  }}\n"
            )));
        }
        let quota = render_dovecot_quota_conf(&os).unwrap();
        assert_eq!(quota.path, "/etc/dovecot/conf.d/99-xpanel-quota.conf");
        let global = quota
            .content
            .find("mail_plugins = $mail_plugins quota\n")
            .unwrap();
        let lmtp = quota
            .content
            .find("protocol lmtp {\n  mail_plugins = $mail_plugins sieve\n}")
            .unwrap();
        assert!(global < lmtp);
        let mailbox =
            render_dovecot_mailbox_conf(&os, "postmaster@srv.example.test", None).unwrap();
        assert!(!mailbox.content.contains("ssl"));
        let tls = MailTls {
            cert_file: "/etc/xpanel/ssl/c/fullchain.pem".to_string(),
            key_file: "/etc/xpanel/ssl/c/privkey.pem".to_string(),
        };
        let secured =
            render_dovecot_mailbox_conf(&os, "postmaster@srv.example.test", Some(&tls)).unwrap();
        assert!(secured.content.contains(
            "recipient_delimiter = +\n\nssl = required\nssl_cert = </etc/xpanel/ssl/c/fullchain.pem\nssl_key = </etc/xpanel/ssl/c/privkey.pem\n\npassdb {"
        ));
        assert_eq!(mailbox.path, "/etc/dovecot/conf.d/11-xpanel-mailboxes.conf");
        assert!(
            mailbox
                .content
                .contains("args = username_format=%Lu /etc/dovecot/xpanel/domains/%Ld.passwd\n")
        );
        assert!(
            mailbox
                .content
                .contains("  postmaster_address = postmaster@srv.example.test\n")
        );
        let fts = render_dovecot_fts_conf(&os).unwrap();
        assert_eq!(fts.path, "/etc/dovecot/conf.d/96-xpanel-fts.conf");
        for f in [auth, special, quota, mailbox, fts] {
            assert_eq!(f.mode, 0o644);
        }
    }

    #[test]
    fn dovecot_sieve_conf_toggles_execute_and_leaves_plugin_loading_to_the_quota_conf() {
        let os = sample_os();
        let plain = render_dovecot_sieve_conf(&os, false).unwrap();
        assert_eq!(plain.path, "/etc/dovecot/conf.d/95-xpanel-sieve.conf");
        assert!(
            plain
                .content
                .contains("sieve_before2 = /etc/dovecot/xpanel/sieve/%Ld/%Ln.boxtrapper.sieve")
        );
        assert!(!plain.content.contains("mail_plugins"));
        assert!(!plain.content.contains("sieve_execute_bin_dir"));
        let exec = render_dovecot_sieve_conf(&os, true).unwrap();
        assert!(
            exec.content
                .contains("  sieve_plugins = sieve_extprograms\n")
        );
        assert!(
            exec.content
                .ends_with("  sieve_execute_exec_timeout = 30s\n}\n")
        );
    }

    #[test]
    fn postmaster_follows_a_dotted_hostname_only() {
        assert_eq!(
            mailbox_postmaster(Some("Srv.Example.Test")),
            "postmaster@srv.example.test"
        );
        assert_eq!(mailbox_postmaster(Some("localhost")), DEFAULT_POSTMASTER);
        assert_eq!(mailbox_postmaster(Some("a@b.test")), DEFAULT_POSTMASTER);
        assert_eq!(mailbox_postmaster(None), DEFAULT_POSTMASTER);
    }

    #[test]
    fn managed_block_is_appended_replaced_in_place_and_stripped() {
        let base = "myhostname = old\nrelayhost =";
        let once = replace_managed_block(base, "a = 1\n");
        assert_eq!(
            once,
            "myhostname = old\nrelayhost =\n# xpanel-managed-begin\na = 1\n# xpanel-managed-end\n"
        );
        assert_eq!(replace_managed_block(&once, "a = 1"), once);
        let edited = format!("{once}tail = 2\n");
        assert_eq!(
            replace_managed_block(&edited, "b = 2"),
            "myhostname = old\nrelayhost =\n# xpanel-managed-begin\nb = 2\n# xpanel-managed-end\ntail = 2\n"
        );
        assert_eq!(
            strip_managed_block(&edited),
            "myhostname = old\nrelayhost =\ntail = 2\n"
        );
        assert_eq!(strip_managed_block(base), base);
        assert_eq!(
            replace_managed_block("", "a = 1"),
            "# xpanel-managed-begin\na = 1\n# xpanel-managed-end\n"
        );
    }

    #[test]
    fn main_cf_block_shadows_earlier_settings_and_gives_them_back() {
        let base = "myhostname = distro\nsmtpd_tls_cert_file = /a\n    /b\nrelayhost =\n";
        let merged = replace_main_cf_block(
            base,
            "myhostname = srv.example.test\nsmtpd_tls_cert_file = /c",
        );
        assert_eq!(
            merged,
            "#xpanel-shadowed: myhostname = distro\n#xpanel-shadowed: smtpd_tls_cert_file = /a\n#xpanel-shadowed:     /b\nrelayhost =\n# xpanel-managed-begin\nmyhostname = srv.example.test\nsmtpd_tls_cert_file = /c\n# xpanel-managed-end\n"
        );
        let edited = format!("{merged}tail = 2\n");
        let again = replace_main_cf_block(&edited, "myhostname = other");
        assert!(again.contains(
            "# xpanel-managed-begin\nmyhostname = other\n# xpanel-managed-end\ntail = 2\n"
        ));
        assert!(again.starts_with(
            "#xpanel-shadowed: myhostname = distro\nsmtpd_tls_cert_file = /a\n    /b\n"
        ));
        assert_eq!(strip_managed_block(&merged), base);
    }

    #[test]
    fn hostname_tls_picks_the_latest_trusted_certificate() {
        let now = parse_iso_millis("2026-12-01T00:00:00Z").unwrap();
        let certs = [
            cert(
                "old",
                &["srv.example.test"],
                CertificateSource::Acme,
                "2027-01-01T00:00:00Z",
            ),
            cert(
                "wild",
                &["*.example.test"],
                CertificateSource::Upload,
                "2027-06-01T00:00:00Z",
            ),
            cert(
                "self",
                &["srv.example.test"],
                CertificateSource::SelfSigned,
                "2030-01-01T00:00:00Z",
            ),
            cert(
                "gone",
                &["srv.example.test"],
                CertificateSource::Acme,
                "2026-11-01T00:00:00Z",
            ),
        ];
        assert_eq!(
            mail_hostname_tls("srv.example.test", &certs, now),
            Some(MailTls {
                cert_file: "/etc/xpanel/ssl/wild/fullchain.pem".to_string(),
                key_file: "/etc/xpanel/ssl/wild/privkey.pem".to_string(),
            })
        );
        assert_eq!(mail_hostname_tls("other.test", &certs, now), None);
        assert_eq!(mail_hostname_tls("localhost", &certs, now), None);
    }

    #[test]
    fn postfix_blocks_carry_tls_submission_and_outbound_transports() {
        let os = sample_os();
        let outbound = render_postfix_outbound_transports(
            &os,
            &[
                OutboundRoute {
                    domain: "b.test".to_string(),
                    ipv4: "192.0.2.20".to_string(),
                    ipv6: None,
                    helo: "mail.b.test".to_string(),
                },
                OutboundRoute {
                    domain: "a.test".to_string(),
                    ipv4: "192.0.2.20".to_string(),
                    ipv6: Some("2001:db8::20".to_string()),
                    helo: "mail.a.test".to_string(),
                },
            ],
        )
        .unwrap();
        assert_eq!(
            outbound.sender_map.path,
            "/etc/postfix/xpanel_sender_transports"
        );
        assert!(
            outbound
                .sender_map
                .content
                .contains("@a.test  xpanel-smtp-192-0-2-20:\n@b.test  xpanel-smtp-192-0-2-20:\n")
        );
        assert_eq!(
            outbound.master_lines,
            [
                "xpanel-smtp-192-0-2-20 unix - - y - - smtp",
                "  -o smtp_bind_address=192.0.2.20",
                "  -o smtp_bind_address6=2001:db8::20",
                "  -o smtp_helo_name=mail.a.test",
            ]
        );
        assert!(
            render_postfix_outbound_transports(
                &os,
                &[OutboundRoute {
                    domain: "a.test".to_string(),
                    ipv4: "192.0.2.20\n  -o x=y".to_string(),
                    ipv6: None,
                    helo: "mail.a.test".to_string(),
                }],
            )
            .is_err()
        );

        let plain = PostfixMailOptions {
            hostname: "srv.example.test".to_string(),
            tls: None,
            outbound: None,
            limit_exceptions: Vec::new(),
            policy: vec![],
            spam_milter: None,
            smtp_tls: None,
            submission_tls: None,
        };
        let main = local_delivery_main_block(&os, &plain).unwrap();
        assert!(main.contains("smtpd_sasl_auth_enable = no\n"));
        assert!(main.ends_with("myhostname = srv.example.test"));
        assert!(!main.contains("smtpd_tls_cert_file"));
        let master = local_submission_master_block(&os, &plain).unwrap();
        assert!(master.starts_with("127.0.0.1:587 inet n - n - - smtpd\n"));
        assert!(master.contains("  -o smtpd_tls_security_level=may\n"));
        assert!(!master.contains("465"));

        let full = PostfixMailOptions {
            hostname: "srv.example.test".to_string(),
            tls: Some(MailTls {
                cert_file: "/etc/xpanel/ssl/c1/fullchain.pem".to_string(),
                key_file: "/etc/xpanel/ssl/c1/privkey.pem".to_string(),
            }),
            outbound: Some(outbound),
            limit_exceptions: Vec::new(),
            policy: vec![
                ("myhostname".to_string(), "mx.example.test".to_string()),
                ("relayhost".to_string(), String::new()),
            ],
            spam_milter: Some("inet:localhost:11332".to_string()),
            smtp_tls: None,
            submission_tls: Some(MailTls {
                cert_file: "/etc/xpanel/ssl/c2/fullchain.pem".to_string(),
                key_file: "/etc/xpanel/ssl/c2/privkey.pem".to_string(),
            }),
        };
        let main = local_delivery_main_block(&os, &full).unwrap();
        assert!(main.contains("smtpd_tls_cert_file = /etc/xpanel/ssl/c1/fullchain.pem\n"));
        assert!(main.contains("smtpd_tls_auth_only = yes\n"));
        assert!(main.contains("myhostname = mx.example.test\n"));
        assert!(!main.contains("srv.example.test"));
        assert!(
            main.contains("smtpd_milters = local:opendkim/opendkim.sock, inet:localhost:11332\n")
        );
        assert!(main.ends_with(
            "sender_dependent_default_transport_maps = texthash:/etc/postfix/xpanel_sender_transports\nrelayhost ="
        ));
        let master = local_submission_master_block(&os, &full).unwrap();
        assert!(master.starts_with(
            "587 inet n - n - - smtpd\n  -o syslog_name=postfix/submission\n  -o smtpd_tls_security_level=encrypt\n"
        ));
        assert!(
            master.contains("465 inet n - n - - smtpd\n  -o syslog_name=postfix/submissions\n")
        );
        assert!(master.contains(
            "  -o smtpd_tls_wrappermode=yes\n  -o smtpd_tls_cert_file=/etc/xpanel/ssl/c2/fullchain.pem\n  -o smtpd_tls_key_file=/etc/xpanel/ssl/c2/privkey.pem\nxpanel-smtp-192-0-2-20 unix"
        ));
        assert!(!master.contains("127.0.0.1:587"));

        let remote = PostfixMailOptions {
            limit_exceptions: vec!["192.0.2.0/24".to_string(), "2001:db8::/32".to_string()],
            ..plain.clone()
        };
        assert!(local_delivery_main_block(&os, &remote).unwrap().ends_with(
            "smtpd_client_event_limit_exceptions = $mynetworks 192.0.2.0/24 [2001:db8::]/32"
        ));
        let injected = PostfixMailOptions {
            limit_exceptions: vec!["192.0.2.0/24\nrelayhost = x".to_string()],
            ..plain
        };
        assert!(local_delivery_main_block(&os, &injected).is_err());
    }

    #[test]
    fn system_aliases_replace_only_the_managed_users() {
        let forwards = system_mail_forwards(
            &serde_json::json!({ "root": "admin@example.net", "nobody": "root", "xpanel": null }),
        )
        .unwrap();
        let file = render_system_aliases(&forwards, Some("postmaster: root\nroot: old\n"));
        assert_eq!(
            file.content,
            "postmaster: root\n# xpanel-system-mail-begin\nroot: admin@example.net\nnobody: root\n# xpanel-system-mail-end\n"
        );
        let again = render_system_aliases(&forwards, Some(&file.content));
        assert_eq!(again.content, file.content);
        assert_eq!(
            system_mail_forwards(
                &serde_json::json!({ "root": "root", "nobody": null, "xpanel": null })
            ),
            Err("root".into())
        );
        assert_eq!(
            system_mail_forwards(
                &serde_json::json!({ "root": "a b@x.y", "nobody": null, "xpanel": null })
            ),
            Err("root".into())
        );
    }
}
