//! Mail service configuration renderers: Dovecot passwd/conf/Sieve/FTS/quota,
//! Postfix virtual/relay/submission maps, managed main.cf/master.cf blocks,
//! DKIM TXT record formatting, domain forwarders, mailing lists, and MTA policies.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use xpanel_core::{Limit, Result};

use crate::RenderedFile;
use crate::dns::{DEFAULT_TTL, validate_record};
use crate::time_util::parse_ymd;
use crate::types::{AccountRef, ConfigTest, HostAction, RecordInput, XpanelOsProfile, ZoneRecord};
use crate::validate::{
    assert_abs_path, assert_account_ref, assert_line, assert_no_control, assert_str_max,
    canonical_ipv4, canonical_ipv6, invalid, is_dns_label, is_domain_name, normalize_dns_name,
    normalize_email, normalize_hosted_email, normalize_hostname, normalize_mailbox_local,
    parse_cidr_strict, service_login, validation_err,
};

pub const XP_VMAIL_BASE: &str = "/var/vmail";
pub const XP_DOVECOT_DIR: &str = "/etc/dovecot";
pub const XP_DOVECOT_PASSWD: &str = "/etc/dovecot/passwd";
pub const XP_DOVECOT_CONF_D: &str = "/etc/dovecot/conf.d";
pub const XP_POSTFIX_DIR: &str = "/etc/postfix";
pub const XP_OPENDKIM_DIR: &str = "/etc/opendkim";
pub const DOVECOT_PASSWD_MODE: u32 = 0o640;

pub const VMAIL_UID: u32 = 5000;
pub const VMAIL_GID: u32 = 5000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailboxInput {
    pub email: String,
    pub password_hash: String,
    pub quota_mb: Limit,
    #[serde(default)]
    pub suspended: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maildir: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForwarderInput {
    pub source: String,
    pub destinations: Vec<String>,
    #[serde(default)]
    pub keep_copy: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AliasInput {
    pub alias: String,
    pub target: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DomainForwarderInput {
    pub source_domain: String,
    pub target_domain: String,
}

// =================================================================================================
// Dovecot passwd, auth, quota, FTS, Sieve configuration
// =================================================================================================

pub fn assert_dovecot_hash(hash: &str) -> Result<String> {
    let s = assert_line("Dovecot password hash", hash, 512)?.trim();
    if s.contains(':') {
        return Err(invalid(
            "Dovecot password hash",
            "[redacted]",
            "cannot contain ':' field delimiter",
        ));
    }
    if !s.starts_with('{') {
        return Err(invalid(
            "Dovecot password hash",
            "[redacted]",
            "must include a Dovecot scheme prefix such as {BLF-CRYPT} or {ARGON2ID}",
        ));
    }
    let Some(close) = s.find('}') else {
        return Err(invalid(
            "Dovecot password hash",
            "[redacted]",
            "unclosed scheme brace",
        ));
    };
    let scheme = &s[1..close];
    if scheme.is_empty()
        || !scheme
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
    {
        return Err(invalid(
            "Dovecot password hash scheme",
            scheme,
            "invalid scheme characters",
        ));
    }
    let digest = &s[close + 1..];
    if digest.len() < 16 {
        return Err(invalid(
            "Dovecot password hash",
            "[redacted]",
            "hash body is too short",
        ));
    }
    Ok(s.to_string())
}

pub fn mailbox_home_path(local: &str, domain: &str, base: &str) -> Result<String> {
    let l = normalize_mailbox_local(local, "mailbox local-part")?;
    let d = normalize_hostname(domain, "mailbox domain")?;
    let vmail = assert_abs_path("vmail_base", base)?;
    Ok(format!("{vmail}/{d}/{l}"))
}

pub fn dovecot_passwd_line(m: &MailboxInput, vmail_base: Option<&str>) -> Result<String> {
    let parts = normalize_hosted_email(&m.email, "mailbox email")?;
    let hash = if m.suspended {
        "*LOCKED*".to_string()
    } else {
        assert_dovecot_hash(&m.password_hash)?
    };
    let base = vmail_base.unwrap_or(XP_VMAIL_BASE);
    let home = match &m.maildir {
        Some(dir) => assert_abs_path("maildir", dir)?.to_string(),
        None => mailbox_home_path(&parts.local, &parts.domain, base)?,
    };
    let quota_rule = match m.quota_mb {
        Limit::Unlimited => "userdb_quota_rule=*:bytes=0".to_string(),
        Limit::Bounded(mb) => format!("userdb_quota_rule=*:storage={mb}M"),
    };
    let allow_nets = if m.suspended {
        " nopassword nologin"
    } else {
        ""
    };
    Ok(format!(
        "{login}:{hash}:{uid}:{gid}::{home}::{quota_rule}{allow_nets}",
        login = service_login(&parts.local, &parts.domain)?,
        uid = VMAIL_UID,
        gid = VMAIL_GID,
    ))
}

pub fn dovecot_passwd_file(
    mailboxes: &[MailboxInput],
    vmail_base: Option<&str>,
    path: Option<&str>,
) -> Result<RenderedFile> {
    let mut seen = BTreeSet::new();
    let mut sorted = mailboxes.to_vec();
    sorted.sort_by(|a, b| a.email.cmp(&b.email));
    let mut lines = Vec::with_capacity(sorted.len());
    for m in &sorted {
        let parts = normalize_hosted_email(&m.email, "mailbox email")?;
        let key = service_login(&parts.local, &parts.domain)?;
        if !seen.insert(key.clone()) {
            return Err(invalid("mailbox", &key, "duplicate mailbox email"));
        }
        lines.push(dovecot_passwd_line(m, vmail_base)?);
    }
    let content = if lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", lines.join("\n"))
    };
    Ok(RenderedFile {
        path: assert_abs_path("passwd_path", path.unwrap_or(XP_DOVECOT_PASSWD))?.to_string(),
        content,
        mode: DOVECOT_PASSWD_MODE,
    })
}

pub fn render_dovecot_auth_conf(passwd_path: Option<&str>) -> Result<RenderedFile> {
    let pw = assert_abs_path("passwd_path", passwd_path.unwrap_or(XP_DOVECOT_PASSWD))?;
    let content = format!(
        "# Managed by xPanel — do not edit manually\n\
auth_mechanisms = plain login\n\
disable_plaintext_auth = yes\n\n\
passdb {{\n\
  driver = passwd-file\n\
  args = scheme=BLF-CRYPT username_format=%u {pw}\n\
}}\n\n\
userdb {{\n\
  driver = passwd-file\n\
  args = username_format=%u {pw}\n\
  default_fields = uid={VMAIL_UID} gid={VMAIL_GID} home={XP_VMAIL_BASE}/%d/%n\n\
}}\n\n\
service auth {{\n\
  unix_listener /var/spool/postfix/private/auth {{\n\
    mode = 0660\n\
    user = postfix\n\
    group = postfix\n\
  }}\n\
}}\n"
    );
    Ok(RenderedFile {
        path: format!("{XP_DOVECOT_CONF_D}/10-xpanel-auth.conf"),
        content,
        mode: 0o644,
    })
}

pub fn render_dovecot_mailbox_conf(vmail_base: Option<&str>) -> Result<RenderedFile> {
    let base = assert_abs_path("vmail_base", vmail_base.unwrap_or(XP_VMAIL_BASE))?;
    let content = format!(
        "# Managed by xPanel — mail location and LMTP\n\
mail_location = maildir:{base}/%d/%n/Maildir\n\
mail_uid = {VMAIL_UID}\n\
mail_gid = {VMAIL_GID}\n\
first_valid_uid = {VMAIL_UID}\n\
last_valid_uid = {VMAIL_UID}\n\n\
service lmtp {{\n\
  unix_listener /var/spool/postfix/private/dovecot-lmtp {{\n\
    mode = 0600\n\
    user = postfix\n\
    group = postfix\n\
  }}\n\
}}\n"
    );
    Ok(RenderedFile {
        path: format!("{XP_DOVECOT_CONF_D}/10-xpanel-mail.conf"),
        content,
        mode: 0o644,
    })
}

pub fn render_dovecot_special_use_conf() -> RenderedFile {
    let content = "# Managed by xPanel — RFC 6154 special-use mailboxes\n\
namespace inbox {\n\
  inbox = yes\n\
  mailbox Drafts {\n\
    auto = subscribe\n\
    special_use = \\Drafts\n\
  }\n\
  mailbox Junk {\n\
    auto = subscribe\n\
    special_use = \\Junk\n\
  }\n\
  mailbox Sent {\n\
    auto = subscribe\n\
    special_use = \\Sent\n\
  }\n\
  mailbox Trash {\n\
    auto = subscribe\n\
    special_use = \\Trash\n\
  }\n\
}\n"
    .to_string();
    RenderedFile {
        path: format!("{XP_DOVECOT_CONF_D}/15-xpanel-mailboxes.conf"),
        content,
        mode: 0o644,
    }
}

pub fn render_dovecot_quota_conf(warning_script_path: Option<&str>) -> Result<RenderedFile> {
    let script = assert_abs_path(
        "warning_script",
        warning_script_path.unwrap_or("/usr/local/libexec/xpanel/quota-warning.sh"),
    )?;
    let content = format!(
        "# Managed by xPanel — Dovecot Maildir++ quota enforcement\n\
mail_plugins = $mail_plugins quota\n\
protocol imap {{\n\
  mail_plugins = $mail_plugins imap_quota\n\
}}\n\n\
plugin {{\n\
  quota = count:User quota\n\
  quota_vsizes = yes\n\
  quota_warning = storage=95%% quota-warning 95 %u\n\
  quota_warning2 = storage=80%% quota-warning 80 %u\n\
}}\n\n\
service quota-warning {{\n\
  executable = script {script}\n\
  user = vmail\n\
  unix_listener quota-warning {{\n\
    user = vmail\n\
  }}\n\
}}\n"
    );
    Ok(RenderedFile {
        path: format!("{XP_DOVECOT_CONF_D}/90-xpanel-quota.conf"),
        content,
        mode: 0o644,
    })
}

pub fn render_dovecot_xpanel_conf(
    tls_cert_path: &str,
    tls_key_path: &str,
    postmaster_email: &str,
) -> Result<RenderedFile> {
    let cert = assert_abs_path("tls_cert_path", tls_cert_path)?;
    let key = assert_abs_path("tls_key_path", tls_key_path)?;
    let pm = normalize_email(postmaster_email, "postmaster_email")?;
    let pm_addr = service_login(&pm.local, &pm.domain)?;
    let content = format!(
        "# Managed by xPanel — TLS & protocol defaults\n\
protocols = imap pop3 lmtp sieve\n\
ssl = required\n\
ssl_cert = <{cert}\n\
ssl_key = <{key}\n\
ssl_min_protocol = TLSv1.2\n\
ssl_prefer_server_ciphers = yes\n\n\
protocol lmtp {{\n\
  postmaster_address = {pm_addr}\n\
  mail_plugins = $mail_plugins quota sieve\n\
}}\n"
    );
    Ok(RenderedFile {
        path: format!("{XP_DOVECOT_CONF_D}/99-xpanel.conf"),
        content,
        mode: 0o644,
    })
}

pub fn render_dovecot_sieve_conf(vmail_base: Option<&str>) -> Result<RenderedFile> {
    let base = assert_abs_path("vmail_base", vmail_base.unwrap_or(XP_VMAIL_BASE))?;
    let content = format!(
        "# Managed by xPanel — Pigeonhole Sieve & ManageSieve\n\
plugin {{\n\
  sieve = file:{base}/%d/%n/sieve;active={base}/%d/%n/.dovecot.sieve\n\
  sieve_default = {XP_DOVECOT_DIR}/sieve/default.sieve\n\
  sieve_before = {XP_DOVECOT_DIR}/sieve/before.d/\n\
  sieve_max_script_size = 1M\n\
  sieve_max_actions = 32\n\
  sieve_max_redirects = 4\n\
}}\n\n\
service managesieve-login {{\n\
  inet_listener sieve {{\n\
    port = 4190\n\
  }}\n\
}}\n"
    );
    Ok(RenderedFile {
        path: format!("{XP_DOVECOT_CONF_D}/90-xpanel-sieve.conf"),
        content,
        mode: 0o644,
    })
}

pub fn render_dovecot_fts_conf(enabled: bool) -> RenderedFile {
    let content = if enabled {
        "# Managed by xPanel — Full-Text Search (Solr/Flatcurve)\n\
mail_plugins = $mail_plugins fts fts_flatcurve\n\
plugin {\n\
  fts = flatcurve\n\
  fts_autoindex = yes\n\
  fts_enforced = yes\n\
}\n"
        .to_string()
    } else {
        "# Managed by xPanel — FTS disabled\n".to_string()
    };
    RenderedFile {
        path: format!("{XP_DOVECOT_CONF_D}/90-xpanel-fts.conf"),
        content,
        mode: 0o644,
    }
}

pub fn render_quota_warning_script(
    postmaster_email: &str,
    path: Option<&str>,
) -> Result<RenderedFile> {
    let pm = normalize_email(postmaster_email, "postmaster_email")?;
    let from = service_login(&pm.local, &pm.domain)?;
    let target = assert_abs_path(
        "warning_script",
        path.unwrap_or("/usr/local/libexec/xpanel/quota-warning.sh"),
    )?;
    let content = format!(
        "#!/bin/sh\n\
PERCENT=\"$1\"\n\
USER=\"$2\"\n\
cat << EOF | /usr/libexec/dovecot/dovecot-lda -d \"$USER\" -o \"plugin/quota=count:User quota:noenforcing\"\n\
From: {from}\n\
Subject: Mailbox quota warning ($PERCENT% full)\n\n\
Your mailbox ($USER) is now $PERCENT% full. Please remove unneeded messages or archive old mail to avoid delivery rejection.\n\
EOF\n"
    );
    Ok(RenderedFile {
        path: target.to_string(),
        content,
        mode: 0o755,
    })
}

pub fn mailbox_postmaster(domain: &str) -> Result<String> {
    let d = normalize_hostname(domain, "domain")?;
    Ok(format!("postmaster@{d}"))
}

pub fn resolve_mailbox_postmaster(
    configured: Option<&str>,
    server_hostname: &str,
) -> Result<String> {
    if let Some(raw) = configured.map(str::trim).filter(|s| !s.is_empty()) {
        let parsed = normalize_email(raw, "postmaster")?;
        return service_login(&parsed.local, &parsed.domain);
    }
    mailbox_postmaster(server_hostname)
}

// =================================================================================================
// Postfix virtual maps, main.cf/master.cf managed blocks, local submission & MTA tuning
// =================================================================================================

pub fn render_postfix_maps(
    domains: &[String],
    mailboxes: &[MailboxInput],
    forwarders: &[ForwarderInput],
    aliases: &[AliasInput],
    vmail_base: Option<&str>,
) -> Result<Vec<RenderedFile>> {
    let mut dom_set = BTreeSet::new();
    for d in domains {
        dom_set.insert(normalize_hostname(d, "mail domain")?);
    }
    let base = assert_abs_path("vmail_base", vmail_base.unwrap_or(XP_VMAIL_BASE))?;

    let mut vmailbox_lines = Vec::new();
    let mut sender_login_map = BTreeMap::<String, BTreeSet<String>>::new();

    for m in mailboxes {
        let parts = normalize_hosted_email(&m.email, "mailbox email")?;
        let addr = service_login(&parts.local, &parts.domain)?;
        dom_set.insert(parts.domain.clone());
        let maildir = match &m.maildir {
            Some(dir) => format!("{}/Maildir/", assert_abs_path("maildir", dir)?),
            None => format!("{base}/{}/{}/Maildir/", parts.domain, parts.local),
        };
        if !m.suspended {
            vmailbox_lines.push(format!("{addr} {maildir}"));
            sender_login_map
                .entry(addr.clone())
                .or_default()
                .insert(addr);
        }
    }

    let mut virtual_map = BTreeMap::<String, BTreeSet<String>>::new();
    for f in forwarders {
        let src = normalize_hosted_email(&f.source, "forwarder source")?;
        let src_addr = service_login(&src.local, &src.domain)?;
        dom_set.insert(src.domain);
        let dests = virtual_map.entry(src_addr.clone()).or_default();
        if f.keep_copy {
            dests.insert(src_addr);
        }
        for d in &f.destinations {
            let p = normalize_email(d, "forwarder destination")?;
            dests.insert(service_login(&p.local, &p.domain)?);
        }
    }
    for a in aliases {
        let src = normalize_hosted_email(&a.alias, "alias address")?;
        let src_addr = service_login(&src.local, &src.domain)?;
        dom_set.insert(src.domain);
        let dst = normalize_email(&a.target, "alias target")?;
        let dst_addr = service_login(&dst.local, &dst.domain)?;
        virtual_map
            .entry(src_addr.clone())
            .or_default()
            .insert(dst_addr.clone());
        sender_login_map
            .entry(src_addr)
            .or_default()
            .insert(dst_addr);
    }

    vmailbox_lines.sort();
    let vdomains_content = if dom_set.is_empty() {
        String::new()
    } else {
        format!(
            "{}\n",
            dom_set.iter().cloned().collect::<Vec<_>>().join("\n")
        )
    };
    let vmailbox_content = if vmailbox_lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", vmailbox_lines.join("\n"))
    };
    let virtual_lines: Vec<String> = virtual_map
        .into_iter()
        .map(|(k, v)| format!("{k} {}", v.into_iter().collect::<Vec<_>>().join(", ")))
        .collect();
    let virtual_content = if virtual_lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", virtual_lines.join("\n"))
    };
    let sender_lines: Vec<String> = sender_login_map
        .into_iter()
        .map(|(k, v)| format!("{k} {}", v.into_iter().collect::<Vec<_>>().join(", ")))
        .collect();
    let sender_content = if sender_lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", sender_lines.join("\n"))
    };

    Ok(vec![
        RenderedFile {
            path: format!("{XP_POSTFIX_DIR}/virtual_domains"),
            content: vdomains_content,
            mode: 0o644,
        },
        RenderedFile {
            path: format!("{XP_POSTFIX_DIR}/vmailbox"),
            content: vmailbox_content,
            mode: 0o644,
        },
        RenderedFile {
            path: format!("{XP_POSTFIX_DIR}/virtual"),
            content: virtual_content,
            mode: 0o644,
        },
        RenderedFile {
            path: format!("{XP_POSTFIX_DIR}/sender_login_maps"),
            content: sender_content,
            mode: 0o644,
        },
    ])
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PostfixMainInput {
    pub myhostname: String,
    pub tls_cert_path: String,
    pub tls_key_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_size_limit_mb: Option<u32>,
    #[serde(default = "default_submission_port")]
    pub submission_port: u16,
    #[serde(default)]
    pub with_opendkim: bool,
    #[serde(default = "default_dkim_port")]
    pub opendkim_port: u16,
}

fn default_submission_port() -> u16 {
    587
}

fn default_dkim_port() -> u16 {
    8891
}

pub fn postfix_main_settings(opts: &PostfixMainInput) -> Result<BTreeMap<String, String>> {
    let host = normalize_hostname(&opts.myhostname, "myhostname")?;
    let cert = assert_abs_path("tls_cert_path", &opts.tls_cert_path)?;
    let key = assert_abs_path("tls_key_path", &opts.tls_key_path)?;
    let msg_bytes = (opts.message_size_limit_mb.unwrap_or(50) as u64).saturating_mul(1024 * 1024);

    let mut map = BTreeMap::new();
    map.insert("myhostname".to_string(), host);
    map.insert("inet_interfaces".to_string(), "all".to_string());
    map.insert("inet_protocols".to_string(), "all".to_string());
    map.insert(
        "virtual_mailbox_domains".to_string(),
        format!("{XP_POSTFIX_DIR}/virtual_domains"),
    );
    map.insert(
        "virtual_mailbox_maps".to_string(),
        format!("hash:{XP_POSTFIX_DIR}/vmailbox"),
    );
    map.insert(
        "virtual_alias_maps".to_string(),
        format!("hash:{XP_POSTFIX_DIR}/virtual"),
    );
    map.insert(
        "virtual_transport".to_string(),
        "lmtp:unix:private/dovecot-lmtp".to_string(),
    );
    map.insert("smtpd_sasl_type".to_string(), "dovecot".to_string());
    map.insert("smtpd_sasl_path".to_string(), "private/auth".to_string());
    map.insert("smtpd_sasl_auth_enable".to_string(), "yes".to_string());
    map.insert(
        "smtpd_sender_login_maps".to_string(),
        format!("hash:{XP_POSTFIX_DIR}/sender_login_maps"),
    );
    map.insert("smtpd_tls_cert_file".to_string(), cert.to_string());
    map.insert("smtpd_tls_key_file".to_string(), key.to_string());
    map.insert("smtpd_tls_security_level".to_string(), "may".to_string());
    map.insert("smtp_tls_security_level".to_string(), "may".to_string());
    map.insert(
        "smtpd_tls_mandatory_protocols".to_string(),
        "!SSLv2,!SSLv3,!TLSv1,!TLSv1.1".to_string(),
    );
    map.insert("message_size_limit".to_string(), msg_bytes.to_string());
    if opts.with_opendkim {
        let milter = format!("inet:127.0.0.1:{}", opts.opendkim_port);
        map.insert("smtpd_milters".to_string(), milter.clone());
        map.insert("non_smtpd_milters".to_string(), milter);
        map.insert("milter_default_action".to_string(), "accept".to_string());
    }
    Ok(map)
}

pub fn render_postfix_main_fragment(opts: &PostfixMainInput) -> Result<RenderedFile> {
    let settings = postfix_main_settings(opts)?;
    let mut lines = vec!["# Managed by xPanel — Postfix main.cf directives".to_string()];
    for (k, v) in settings {
        lines.push(format!("{k} = {v}"));
    }
    Ok(RenderedFile {
        path: format!("{XP_POSTFIX_DIR}/xpanel-main.cf"),
        content: format!("{}\n", lines.join("\n")),
        mode: 0o644,
    })
}

pub fn postconf_action(key: &str, value: &str) -> Result<HostAction> {
    assert_no_control("postconf key", key, 64)?;
    assert_line("postconf value", value, 512)?;
    if !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(invalid("postconf key", key, "must match [A-Za-z0-9_]+"));
    }
    Ok(HostAction::Exec {
        argv: vec![
            "/usr/sbin/postconf".to_string(),
            "-e".to_string(),
            format!("{key} = {value}"),
        ],
        run_as_user: None,
        creates: None,
    })
}

pub fn postfix_client_services(with_submission: bool, with_smtps: bool) -> String {
    let mut out = Vec::new();
    if with_submission {
        out.push(
            "submission inet n       -       y       -       -       smtpd\n\
  -o syslog_name=postfix/submission\n\
  -o smtpd_tls_security_level=encrypt\n\
  -o smtpd_sasl_auth_enable=yes\n\
  -o smtpd_tls_auth_only=yes\n\
  -o smtpd_reject_unlisted_recipient=no\n\
  -o smtpd_client_restrictions=permit_sasl_authenticated,reject\n\
  -o smtpd_sender_restrictions=reject_sender_login_mismatch\n\
  -o milter_macro_daemon_name=ORIGINATING"
                .to_string(),
        );
    }
    if with_smtps {
        out.push(
            "smtps     inet  n       -       y       -       -       smtpd\n\
  -o syslog_name=postfix/smtps\n\
  -o smtpd_tls_wrappermode=yes\n\
  -o smtpd_sasl_auth_enable=yes\n\
  -o smtpd_client_restrictions=permit_sasl_authenticated,reject\n\
  -o smtpd_sender_restrictions=reject_sender_login_mismatch\n\
  -o milter_macro_daemon_name=ORIGINATING"
                .to_string(),
        );
    }
    out.join("\n")
}

pub fn replace_managed_block(existing: &str, marker_id: &str, body: &str) -> Result<String> {
    assert_line("marker_id", marker_id, 64)?;
    let begin = format!("# BEGIN XPANEL {marker_id}");
    let end = format!("# END XPANEL {marker_id}");
    let block = format!("{begin}\n{}\n{end}", body.trim_end());

    if let Some(b_pos) = existing.find(&begin)
        && let Some(e_rel) = existing[b_pos..].find(&end)
    {
        let e_pos = b_pos + e_rel + end.len();
        let prefix = existing[..b_pos].trim_end_matches('\n');
        let suffix = existing[e_pos..].trim_start_matches('\n');
        let mut out = String::new();
        if !prefix.is_empty() {
            out.push_str(prefix);
            out.push('\n');
        }
        out.push_str(&block);
        out.push('\n');
        if !suffix.is_empty() {
            out.push_str(suffix);
            if !suffix.ends_with('\n') {
                out.push('\n');
            }
        }
        return Ok(out);
    }
    let trimmed = existing.trim_end_matches('\n');
    if trimmed.is_empty() {
        Ok(format!("{block}\n"))
    } else {
        Ok(format!("{trimmed}\n\n{block}\n"))
    }
}

pub fn local_delivery_main_block(myhostname: &str, mynetworks: &[String]) -> Result<String> {
    let host = normalize_hostname(myhostname, "myhostname")?;
    let mut nets = vec!["127.0.0.0/8".to_string(), "[::1]/128".to_string()];
    for n in mynetworks {
        let c = parse_cidr_strict(n, "mynetworks")?;
        nets.push(crate::validate::format_cidr(c));
    }
    nets.dedup();
    Ok(format!(
        "myhostname = {host}\n\
mydestination = localhost\n\
mynetworks = {}\n\
virtual_transport = lmtp:unix:private/dovecot-lmtp",
        nets.join(" ")
    ))
}

pub fn local_submission_master_block() -> String {
    postfix_client_services(true, true)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalSubmissionAuthProbe {
    pub dovecot_auth_socket: String,
    pub master_cf_has_submission: bool,
    pub main_cf_sasl_enabled: bool,
    pub ready: bool,
    pub issues: Vec<String>,
}

pub fn probe_local_submission_auth(main_cf: &str, master_cf: &str) -> LocalSubmissionAuthProbe {
    let mut issues = Vec::new();
    let has_sasl = main_cf.contains("smtpd_sasl_auth_enable = yes")
        || main_cf.contains("smtpd_sasl_auth_enable=yes");
    let has_dovecot = main_cf.contains("smtpd_sasl_type = dovecot")
        || main_cf.contains("smtpd_sasl_type=dovecot");
    let has_sub = master_cf.contains("submission ") && master_cf.contains("smtpd");
    if !has_sasl {
        issues.push("main.cf missing smtpd_sasl_auth_enable = yes".to_string());
    }
    if !has_dovecot {
        issues.push("main.cf missing smtpd_sasl_type = dovecot".to_string());
    }
    if !has_sub {
        issues.push("master.cf missing submission smtpd service".to_string());
    }
    LocalSubmissionAuthProbe {
        dovecot_auth_socket: "/var/spool/postfix/private/auth".to_string(),
        master_cf_has_submission: has_sub,
        main_cf_sasl_enabled: has_sasl && has_dovecot,
        ready: issues.is_empty(),
        issues,
    }
}

pub fn mail_config_tests() -> Vec<ConfigTest> {
    vec![
        ConfigTest {
            name: "postfix-check".to_string(),
            argv: vec!["/usr/sbin/postfix".to_string(), "check".to_string()],
        },
        ConfigTest {
            name: "doveconf-check".to_string(),
            argv: vec!["/usr/bin/doveconf".to_string(), "-n".to_string()],
        },
    ]
}

pub fn render_client_limit_exceptions(cidrs_or_ips: &[String]) -> Result<RenderedFile> {
    let mut lines = vec!["# Managed by xPanel — smtpd_client_event_limit_exceptions".to_string()];
    for raw in cidrs_or_ips {
        let s = raw.trim();
        if s.is_empty() {
            continue;
        }
        if s.contains('/') {
            let c = parse_cidr_strict(s, "client limit exception CIDR")?;
            lines.push(format!("{} OK", crate::validate::format_cidr(c)));
        } else if let Ok(v4) = canonical_ipv4(s, "client limit exception IPv4") {
            lines.push(format!("{v4} OK"));
        } else if let Ok(v6) = canonical_ipv6(s, "client limit exception IPv6") {
            lines.push(format!("{v6} OK"));
        } else {
            let host = normalize_hostname(s, "client limit exception host")?;
            lines.push(format!("{host} OK"));
        }
    }
    Ok(RenderedFile {
        path: format!("{XP_POSTFIX_DIR}/client_limit_exceptions"),
        content: format!("{}\n", lines.join("\n")),
        mode: 0o644,
    })
}

pub fn render_domain_forwarders_map(
    entries: &[DomainForwarderInput],
    path: Option<&str>,
) -> Result<RenderedFile> {
    let target = assert_abs_path(
        "domain_forwarders_path",
        path.unwrap_or("/etc/postfix/domain_forwarders"),
    )?;
    let mut seen = BTreeSet::new();
    let mut lines =
        vec!["# Managed by xPanel — domain-level forwarders (virtual_alias_maps)".to_string()];
    for entry in entries {
        let src = normalize_hostname(&entry.source_domain, "sourceDomain")?;
        let dst = normalize_hostname(&entry.target_domain, "targetDomain")?;
        if src == dst {
            return Err(invalid(
                "domain forwarder",
                &src,
                "source and target domain cannot be identical",
            ));
        }
        if !seen.insert(src.clone()) {
            return Err(invalid("domain forwarder", &src, "duplicate source domain"));
        }
        lines.push(format!("@{src} @{dst}"));
    }
    Ok(RenderedFile {
        path: target.to_string(),
        content: format!("{}\n", lines.join("\n")),
        mode: 0o644,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailingListInput {
    pub address: String,
    pub members: Vec<String>,
    #[serde(default)]
    pub moderators: Vec<String>,
    #[serde(default)]
    pub members_only_post: bool,
}

pub fn render_mailing_list_config(list: &MailingListInput) -> Result<Vec<RenderedFile>> {
    let addr = normalize_hosted_email(&list.address, "mailing list address")?;
    let list_addr = service_login(&addr.local, &addr.domain)?;
    let mut members = BTreeSet::new();
    for m in &list.members {
        let mp = normalize_email(m, "mailing list member")?;
        members.insert(service_login(&mp.local, &mp.domain)?);
    }
    let members_vec: Vec<String> = members.into_iter().collect();
    let alias_line = if members_vec.is_empty() {
        String::new()
    } else {
        format!("{list_addr} {}\n", members_vec.join(", "))
    };
    let mut meta_lines = vec![
        format!("# Managed by xPanel — mailing list {list_addr}"),
        format!("list = {list_addr}"),
        format!(
            "members_only_post = {}",
            if list.members_only_post { "yes" } else { "no" }
        ),
    ];
    if !list.moderators.is_empty() {
        let mut mods = Vec::new();
        for md in &list.moderators {
            let p = normalize_email(md, "moderator email")?;
            mods.push(service_login(&p.local, &p.domain)?);
        }
        meta_lines.push(format!("moderators = {}", mods.join(", ")));
    }
    let slug = format!("{}__{}", addr.domain, addr.local);
    Ok(vec![
        RenderedFile {
            path: format!("{XP_POSTFIX_DIR}/lists/{slug}.aliases"),
            content: alias_line,
            mode: 0o644,
        },
        RenderedFile {
            path: format!("{XP_POSTFIX_DIR}/lists/{slug}.conf"),
            content: format!("{}\n", meta_lines.join("\n")),
            mode: 0o644,
        },
    ])
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MtaAdvancedInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_host: Option<String>,
    #[serde(default = "default_relay_port")]
    pub relay_port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_username: Option<String>,
    #[serde(default)]
    pub rate_limit_per_hour: Option<u32>,
    #[serde(default)]
    pub rbl_hosts: Vec<String>,
    #[serde(default)]
    pub require_tls_outbound: bool,
}

fn default_relay_port() -> u16 {
    587
}

pub fn render_mta_advanced_config(opts: &MtaAdvancedInput) -> Result<Vec<RenderedFile>> {
    let mut main_lines = vec!["# Managed by xPanel — advanced MTA settings".to_string()];
    if let Some(rh) = opts
        .relay_host
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let host = normalize_hostname(rh, "relay_host")?;
        if opts.relay_port == 0 {
            return Err(invalid("relay_port", "0", "port must be 1..=65535"));
        }
        main_lines.push(format!("relayhost = [{host}]:{}", opts.relay_port));
        if opts.relay_username.is_some() {
            main_lines.push("smtp_sasl_auth_enable = yes".to_string());
            main_lines.push(format!(
                "smtp_sasl_password_maps = hash:{XP_POSTFIX_DIR}/sasl_passwd"
            ));
            main_lines.push("smtp_sasl_security_options = noanonymous".to_string());
        }
    }
    if let Some(rate) = opts.rate_limit_per_hour {
        let per_min = (rate / 60).max(1);
        main_lines.push("anvil_rate_time_unit = 60s".to_string());
        main_lines.push(format!("smtpd_client_message_rate_limit = {per_min}"));
    }
    if !opts.rbl_hosts.is_empty() {
        let mut rbls = Vec::new();
        for r in &opts.rbl_hosts {
            let h = normalize_dns_name(r, "RBL host")?;
            rbls.push(format!("reject_rbl_client {h}"));
        }
        main_lines.push(format!(
            "smtpd_recipient_restrictions = permit_sasl_authenticated, permit_mynetworks, reject_unauth_destination, {}",
            rbls.join(", ")
        ));
    }
    main_lines.push(format!(
        "smtp_tls_security_level = {}",
        if opts.require_tls_outbound {
            "encrypt"
        } else {
            "may"
        }
    ));

    Ok(vec![RenderedFile {
        path: format!("{XP_POSTFIX_DIR}/xpanel-mta-advanced.cf"),
        content: format!("{}\n", main_lines.join("\n")),
        mode: 0o644,
    }])
}

// =================================================================================================
// Sieve scripts & DKIM DNS records
// =================================================================================================

fn sieve_quote(v: &str, what: &str) -> Result<String> {
    assert_str_max(what, v, 4096)?;
    let escaped = v.replace('\\', "\\\\").replace('"', "\\\"");
    Ok(format!("\"{escaped}\""))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VacationInput {
    pub enabled: bool,
    pub subject: String,
    pub body: String,
    #[serde(default = "default_vacation_days")]
    pub days: u16,
    #[serde(default)]
    pub addresses: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_date: Option<String>,
}

fn default_vacation_days() -> u16 {
    7
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SieveMatchField {
    From,
    To,
    Subject,
    Header,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SieveMatchKind {
    Contains,
    Is,
    Matches,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SieveActionKind {
    Fileinto,
    Redirect,
    Discard,
    Keep,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SieveFilterRule {
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub field: SieveMatchField,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_name: Option<String>,
    pub match_kind: SieveMatchKind,
    pub pattern: String,
    pub action: SieveActionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_arg: Option<String>,
    #[serde(default)]
    pub stop: bool,
}

fn default_true() -> bool {
    true
}

pub fn render_vacation_sieve(v: &VacationInput) -> Result<String> {
    if !v.enabled {
        return Ok(String::new());
    }
    if v.days == 0 || v.days > 90 {
        return Err(invalid(
            "vacation days",
            &v.days.to_string(),
            "must be 1..=90",
        ));
    }
    if let Some(sd) = &v.start_date
        && parse_ymd(sd).is_none()
    {
        return Err(invalid("vacation startDate", sd, "must be YYYY-MM-DD"));
    }
    if let Some(ed) = &v.end_date
        && parse_ymd(ed).is_none()
    {
        return Err(invalid("vacation endDate", ed, "must be YYYY-MM-DD"));
    }
    let subj = sieve_quote(&v.subject, "vacation subject")?;
    let body = sieve_quote(&v.body, "vacation body")?;
    let mut addrs = Vec::new();
    for a in &v.addresses {
        let p = normalize_email(a, "vacation address")?;
        addrs.push(format!("\"{}\"", service_login(&p.local, &p.domain)?));
    }
    let addr_clause = if addrs.is_empty() {
        String::new()
    } else {
        format!(" :addresses [{}]", addrs.join(", "))
    };
    let mut block = format!(
        "vacation :days {}{addr_clause} :subject {subj} {body};",
        v.days
    );
    if let (Some(sd), Some(ed)) = (&v.start_date, &v.end_date) {
        block = format!(
            "if allof (currentdate :value \"ge\" \"date\" \"{sd}\", currentdate :value \"le\" \"date\" \"{ed}\") {{\n  {block}\n}}"
        );
    } else if let Some(sd) = &v.start_date {
        block = format!("if currentdate :value \"ge\" \"date\" \"{sd}\" {{\n  {block}\n}}");
    } else if let Some(ed) = &v.end_date {
        block = format!("if currentdate :value \"le\" \"date\" \"{ed}\" {{\n  {block}\n}}");
    }
    Ok(block)
}

pub fn render_sieve_filter_script(rules: &[SieveFilterRule]) -> Result<String> {
    let mut requires = BTreeSet::new();
    requires.insert("fileinto");
    let mut blocks = Vec::new();

    for rule in rules {
        if !rule.enabled {
            continue;
        }
        assert_line("filter rule name", &rule.name, 128)?;
        let op = match rule.match_kind {
            SieveMatchKind::Contains => ":contains",
            SieveMatchKind::Is => ":is",
            SieveMatchKind::Matches => ":matches",
        };
        let header = match rule.field {
            SieveMatchField::From => "From".to_string(),
            SieveMatchField::To => "To".to_string(),
            SieveMatchField::Subject => "Subject".to_string(),
            SieveMatchField::Header => {
                let h = rule
                    .header_name
                    .as_deref()
                    .ok_or_else(|| validation_err("header_name required for custom header rule"))?;
                if h.is_empty()
                    || h.len() > 78
                    || !h.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                {
                    return Err(invalid(
                        "header_name",
                        h,
                        "must match ^[A-Za-z0-9-]{1,78}$ (RFC-safe MIME header token)",
                    ));
                }
                h.to_string()
            }
        };
        let pat = sieve_quote(&rule.pattern, "filter pattern")?;
        let act = match rule.action {
            SieveActionKind::Fileinto => {
                requires.insert("fileinto");
                let folder = rule
                    .action_arg
                    .as_deref()
                    .ok_or_else(|| validation_err("action_arg folder required for fileinto"))?;
                format!("fileinto {};", sieve_quote(folder, "target folder")?)
            }
            SieveActionKind::Redirect => {
                let target = rule
                    .action_arg
                    .as_deref()
                    .ok_or_else(|| validation_err("action_arg email required for redirect"))?;
                let p = normalize_email(target, "redirect email")?;
                format!("redirect \"{}\";", service_login(&p.local, &p.domain)?)
            }
            SieveActionKind::Discard => "discard;".to_string(),
            SieveActionKind::Keep => "keep;".to_string(),
        };
        let stop = if rule.stop { "\n  stop;" } else { "" };
        blocks.push(format!(
            "# rule: {}\n\
if header {op} \"{header}\" {pat} {{\n\
  {act}{stop}\n\
}}",
            rule.name
        ));
    }

    let req_list: Vec<String> = requires.into_iter().map(|r| format!("\"{r}\"")).collect();
    if blocks.is_empty() {
        return Ok("keep;\n".to_string());
    }
    Ok(format!(
        "require [{}];\n\n{}\n",
        req_list.join(", "),
        blocks.join("\n\n")
    ))
}

pub fn render_sieve_script(
    vacation: Option<&VacationInput>,
    rules: &[SieveFilterRule],
) -> Result<String> {
    let mut requires = BTreeSet::new();
    let mut sections = Vec::new();
    if let Some(v) = vacation {
        let vac = render_vacation_sieve(v)?;
        if !vac.is_empty() {
            requires.insert("vacation");
            if v.start_date.is_some() || v.end_date.is_some() {
                requires.insert("date");
                requires.insert("relational");
            }
            sections.push(vac);
        }
    }
    if !rules.is_empty() {
        let filters = render_sieve_filter_script(rules)?;
        if let Some(rest) = filters.strip_prefix("require [")
            && let Some((_, body)) = rest.split_once("];\n\n")
        {
            requires.insert("fileinto");
            sections.push(body.trim_end().to_string());
        }
    }
    if sections.is_empty() {
        return Ok("keep;\n".to_string());
    }
    let reqs: Vec<String> = requires.into_iter().map(|r| format!("\"{r}\"")).collect();
    Ok(format!(
        "require [{}];\n\n{}\n",
        reqs.join(", "),
        sections.join("\n\n")
    ))
}

pub fn sieve_file(email: &str, script: &str, vmail_base: Option<&str>) -> Result<RenderedFile> {
    let parts = normalize_hosted_email(email, "mailbox email")?;
    let base = assert_abs_path("vmail_base", vmail_base.unwrap_or(XP_VMAIL_BASE))?;
    Ok(RenderedFile {
        path: format!("{base}/{}/{}/.dovecot.sieve", parts.domain, parts.local),
        content: script.to_string(),
        mode: 0o640,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailboxPolicyInput {
    pub email: String,
    #[serde(default)]
    pub autoresponder: Option<VacationInput>,
    #[serde(default)]
    pub filters: Vec<SieveFilterRule>,
}

pub fn render_mailbox_policy_sieve_script(policy: &MailboxPolicyInput) -> Result<String> {
    let _ = normalize_hosted_email(&policy.email, "mailbox email")?;
    render_sieve_script(policy.autoresponder.as_ref(), &policy.filters)
}

pub fn render_mailbox_policy_sieve(
    policy: &MailboxPolicyInput,
    vmail_base: Option<&str>,
) -> Result<RenderedFile> {
    let script = render_mailbox_policy_sieve_script(policy)?;
    sieve_file(&policy.email, &script, vmail_base)
}

pub fn sieve_config_test(script_path: &str) -> Result<ConfigTest> {
    let p = assert_abs_path("script_path", script_path)?;
    Ok(ConfigTest {
        name: "sievec".to_string(),
        argv: vec![
            "/usr/bin/sievec".to_string(),
            p.to_string(),
            "/dev/null".to_string(),
        ],
    })
}

pub fn dkim_dns_record(
    zone: &str,
    selector: &str,
    public_key_pem_or_b64: &str,
    ttl: Option<u32>,
) -> Result<ZoneRecord> {
    let z = normalize_zone_local(zone)?;
    if !is_dns_label(selector) {
        return Err(invalid("DKIM selector", selector, "invalid DNS label"));
    }
    assert_no_control("DKIM public key", public_key_pem_or_b64, 4096)?;
    let body: String = public_key_pem_or_b64
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("-----BEGIN ") && !l.starts_with("-----END "))
        .collect::<Vec<_>>()
        .join("");
    if body.is_empty() {
        return Err(validation_err("DKIM public key is empty"));
    }
    validate_record(&RecordInput {
        zone: z,
        name: format!("{selector}._domainkey"),
        record_type: "TXT".to_string(),
        ttl: ttl.unwrap_or(DEFAULT_TTL),
        content: format!("v=DKIM1; h=sha256; k=rsa; p={body}"),
        priority: None,
    })
}

fn normalize_zone_local(zone: &str) -> Result<String> {
    if !is_domain_name(zone.trim().trim_end_matches('.')) {
        return normalize_hostname(zone, "zone");
    }
    normalize_hostname(zone, "zone")
}

// =================================================================================================
// Dovecot Sieve `execute :pipe` renderers: xpanel-boxtrapper & xpanel-list-gate
// =================================================================================================

pub const SIEVE_EXECUTE_BIN_DIR: &str = "/usr/local/sbin/xpanel-sieve-execute";
pub const BOXTRAPPER_PROGRAM_NAME: &str = "xpanel-boxtrapper";
pub const BOXTRAPPER_PROGRAM: &str = "/usr/local/sbin/xpanel-sieve-execute/xpanel-boxtrapper";
pub const LIST_GATE_PROGRAM_NAME: &str = "xpanel-list-gate";
pub const LIST_GATE_PROGRAM: &str = "/usr/local/sbin/xpanel-sieve-execute/xpanel-list-gate";
pub const MAX_SIEVE_REDIRECTS: usize = 4;
pub const LIST_GATE_QUOTA_MB: u64 = 256;

const SIEVE_EXECUTE_SETTINGS: &str = "  sieve_plugins = sieve_extprograms\n\
  sieve_global_extensions = +vnd.dovecot.execute\n\
  sieve_execute_bin_dir = /usr/local/sbin/xpanel-sieve-execute\n\
  sieve_execute_input_eol = lf\n\
  sieve_execute_exec_timeout = 30s\n";

pub fn mailbox_policy_sieve_dir(os: &XpanelOsProfile) -> Result<String> {
    let dovecot_dir = assert_abs_path("dovecot dir", &os.paths.dovecot_dir)?;
    Ok(format!("{dovecot_dir}/xpanel/sieve"))
}

pub fn render_dovecot_policy_sieve_conf(
    os: &XpanelOsProfile,
    execute: bool,
) -> Result<RenderedFile> {
    let dovecot_dir = assert_abs_path("dovecot dir", &os.paths.dovecot_dir)?;
    let sieve_dir = mailbox_policy_sieve_dir(os)?;
    let extra = if execute { SIEVE_EXECUTE_SETTINGS } else { "" };
    let content = format!(
        "# managed by xPanel: Sieve during delivery, mailbox spam policy before the mailbox's own filters\n\
protocol lmtp {{\n\
  mail_plugins = $mail_plugins sieve\n\
}}\n\n\
plugin {{\n\
  sieve = file:~/mail/%Ld/%Ln/sieve;active=~/mail/%Ld/%Ln/.dovecot.sieve\n\
  sieve_before = {sieve_dir}/%Ld/%Ln.sieve\n\
  sieve_before2 = {sieve_dir}/%Ld/%Ln.boxtrapper.sieve\n\
  sieve_extensions = +vacation-seconds\n\
  sieve_max_script_size = 1M\n\
  sieve_max_actions = 32\n\
  sieve_max_redirects = {MAX_SIEVE_REDIRECTS}\n\
  sieve_vacation_min_period = 1h\n\
{extra}}}\n"
    );
    Ok(RenderedFile {
        path: format!("{dovecot_dir}/conf.d/95-xpanel-sieve.conf"),
        content,
        mode: 0o644,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SieveExecutePaths {
    pub script: String,
    pub rules: String,
    pub binary: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SieveExecuteRenderBundle {
    pub files: Vec<RenderedFile>,
    pub pre_actions: Vec<HostAction>,
    pub post_actions: Vec<HostAction>,
    pub execute: bool,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxTrapperMailbox {
    pub address: String,
    pub account: AccountRef,
    pub rules: BoxTrapperRules,
    #[serde(default)]
    pub forward: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxTrapperRenderInput {
    pub program: String,
    #[serde(default)]
    pub mailboxes: Vec<BoxTrapperMailbox>,
}

pub fn boxtrapper_paths(dir: &str, domain: &str, local: &str) -> Result<SieveExecutePaths> {
    let base = assert_abs_path("sieve policy dir", dir)?;
    let dom = normalize_hostname(domain, "mailbox domain")?;
    let loc = normalize_mailbox_local(local, "mailbox local-part")?;
    Ok(SieveExecutePaths {
        script: format!("{base}/{dom}/{loc}.boxtrapper.sieve"),
        rules: format!("{base}/{dom}/{loc}.boxtrapper.json"),
        binary: format!("{base}/{dom}/{loc}.boxtrapper.svbin"),
    })
}

pub fn render_boxtrapper_script(rules_path: &str, forward: &[String]) -> Result<String> {
    let clean_rules = assert_abs_path("rules_path", rules_path)?;
    if forward.len() > MAX_SIEVE_REDIRECTS {
        return Err(validation_err("boxtrapper_forward_limit"));
    }
    let mut requires = vec![
        sieve_quote("vnd.dovecot.execute", "sieve requirement")?,
        sieve_quote("variables", "sieve requirement")?,
    ];
    if !forward.is_empty() {
        requires.push(sieve_quote("copy", "sieve requirement")?);
    }
    let q_prog = sieve_quote(BOXTRAPPER_PROGRAM_NAME, "sieve execute program")?;
    let q_rules = sieve_quote(clean_rules, "rules_path")?;

    let mut lines = vec![
        "# managed by xPanel: BoxTrapper, after the mailbox spam policy and before the mailbox's own filters".to_string(),
        format!("require [{}];", requires.join(", ")),
        format!("if execute :pipe :output \"boxtrapper\" {q_prog} [\"filter\", {q_rules}] {{"),
        "  if string :is \"${boxtrapper}\" \"hold\" {".to_string(),
        "    discard;".to_string(),
        "    stop;".to_string(),
        "  }".to_string(),
    ];
    if !forward.is_empty() {
        lines.push("  if string :is \"${boxtrapper}\" \"allow\" {".to_string());
        for addr in forward {
            let parsed = normalize_email(addr, "boxtrapper forward address")?;
            let q_addr = sieve_quote(
                &service_login(&parsed.local, &parsed.domain)?,
                "forward address",
            )?;
            lines.push(format!("    redirect :copy {q_addr};"));
        }
        lines.push("  }".to_string());
    }
    lines.push("}".to_string());
    lines.push(String::new());
    Ok(lines.join("\n"))
}

pub fn render_boxtrapper(
    os: &XpanelOsProfile,
    input: Option<&BoxTrapperRenderInput>,
) -> Result<SieveExecuteRenderBundle> {
    let Some(inp) = input else {
        return Ok(SieveExecuteRenderBundle::default());
    };
    if inp.program.is_empty() {
        return Err(validation_err("boxtrapper program is required"));
    }
    let dir = mailbox_policy_sieve_dir(os)?;
    let mut pre_actions = vec![
        HostAction::EnsureDir {
            path: SIEVE_EXECUTE_BIN_DIR.to_string(),
            mode: 0o755,
            owner: "root".to_string(),
            group: "root".to_string(),
        },
        HostAction::EnsureDir {
            path: dir.clone(),
            mode: 0o755,
            owner: "root".to_string(),
            group: "root".to_string(),
        },
    ];
    let mut files = vec![RenderedFile {
        path: BOXTRAPPER_PROGRAM.to_string(),
        content: inp.program.clone(),
        mode: 0o755,
    }];
    let mut post_actions = Vec::new();
    let mut domains: BTreeMap<String, String> = BTreeMap::new();

    for box_cfg in &inp.mailboxes {
        assert_account_ref(&box_cfg.account)?;
        let parts = normalize_hosted_email(&box_cfg.address, "mailbox")?;
        if box_cfg.forward.len() > MAX_SIEVE_REDIRECTS {
            return Err(validation_err("boxtrapper_forward_limit"));
        }
        domains.insert(parts.domain.clone(), box_cfg.account.username.clone());
        let paths = boxtrapper_paths(&dir, &parts.domain, &parts.local)?;
        let rules_json = serde_json::to_string(&box_cfg.rules)
            .map_err(|e| validation_err(format!("failed serializing boxtrapper rules: {e}")))?;
        let script = render_boxtrapper_script(&paths.rules, &box_cfg.forward)?;
        files.push(RenderedFile {
            path: paths.rules,
            content: rules_json,
            mode: 0o640,
        });
        files.push(RenderedFile {
            path: paths.script.clone(),
            content: script,
            mode: 0o640,
        });
        post_actions.push(HostAction::Exec {
            argv: vec![
                "/usr/bin/sievec".to_string(),
                "-P".to_string(),
                "sieve_extprograms".to_string(),
                "-x".to_string(),
                "+vnd.dovecot.execute".to_string(),
                paths.script,
            ],
            run_as_user: None,
            creates: None,
        });
        post_actions.push(HostAction::Exec {
            argv: vec![
                "/usr/bin/chown".to_string(),
                format!("root:{}", box_cfg.account.username),
                paths.binary.clone(),
            ],
            run_as_user: None,
            creates: None,
        });
        post_actions.push(HostAction::Exec {
            argv: vec![
                "/usr/bin/chmod".to_string(),
                "0640".to_string(),
                paths.binary,
            ],
            run_as_user: None,
            creates: None,
        });
    }

    for (domain, group) in domains {
        pre_actions.push(HostAction::EnsureDir {
            path: format!("{dir}/{domain}"),
            mode: 0o750,
            owner: "root".to_string(),
            group,
        });
    }

    Ok(SieveExecuteRenderBundle {
        files,
        pre_actions,
        post_actions,
        execute: !inp.mailboxes.is_empty(),
    })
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListGateList {
    pub gate: String,
    pub account: AccountRef,
    pub rules: ListGateRules,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListGateRenderInput {
    pub program: String,
    #[serde(default)]
    pub lists: Vec<ListGateList>,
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

fn gate_parts(gate: &str) -> Result<(String, String)> {
    if !is_valid_autoreply_address(gate) {
        return Err(invalid("list gate user", gate, "is not a hidden user"));
    }
    let (local, domain) = gate
        .split_once('@')
        .ok_or_else(|| invalid("list gate user", gate, "is not a hidden user"))?;
    Ok((local.to_string(), domain.to_string()))
}

pub fn list_gate_paths(dir: &str, gate: &str) -> Result<SieveExecutePaths> {
    let base = assert_abs_path("sieve policy dir", dir)?;
    let (local, domain) = gate_parts(gate)?;
    Ok(SieveExecutePaths {
        script: format!("{base}/{domain}/{local}.sieve"),
        rules: format!("{base}/{domain}/{local}.list.json"),
        binary: format!("{base}/{domain}/{local}.svbin"),
    })
}

pub fn render_list_gate_script(rules_path: &str) -> Result<String> {
    let clean_rules = assert_abs_path("rules_path", rules_path)?;
    let q_prog = sieve_quote(LIST_GATE_PROGRAM_NAME, "sieve execute program")?;
    let q_rules = sieve_quote(clean_rules, "rules_path")?;
    Ok(format!(
        "# managed by xPanel: posting check of a mailing list\n\
require [\"vnd.dovecot.execute\"];\n\
if execute :pipe {q_prog} [\"filter\", {q_rules}] {{\n\
  discard;\n\
  stop;\n\
}}\n"
    ))
}

pub fn render_list_gate(
    os: &XpanelOsProfile,
    input: Option<&ListGateRenderInput>,
) -> Result<SieveExecuteRenderBundle> {
    let Some(inp) = input else {
        return Ok(SieveExecuteRenderBundle::default());
    };
    if inp.program.is_empty() {
        return Err(validation_err("list gate program is required"));
    }
    let dir = mailbox_policy_sieve_dir(os)?;
    let mut pre_actions = vec![
        HostAction::EnsureDir {
            path: SIEVE_EXECUTE_BIN_DIR.to_string(),
            mode: 0o755,
            owner: "root".to_string(),
            group: "root".to_string(),
        },
        HostAction::EnsureDir {
            path: dir.clone(),
            mode: 0o755,
            owner: "root".to_string(),
            group: "root".to_string(),
        },
    ];
    let mut files = vec![RenderedFile {
        path: LIST_GATE_PROGRAM.to_string(),
        content: inp.program.clone(),
        mode: 0o755,
    }];
    let mut post_actions = Vec::new();
    let mut domains: BTreeMap<String, String> = BTreeMap::new();

    for list in &inp.lists {
        assert_account_ref(&list.account)?;
        let (_, domain) = gate_parts(&list.gate)?;
        domains.insert(domain, list.account.username.clone());
        let paths = list_gate_paths(&dir, &list.gate)?;
        let rules_json = serde_json::to_string(&list.rules)
            .map_err(|e| validation_err(format!("failed serializing list gate rules: {e}")))?;
        let script = render_list_gate_script(&paths.rules)?;
        files.push(RenderedFile {
            path: paths.rules,
            content: rules_json,
            mode: 0o640,
        });
        files.push(RenderedFile {
            path: paths.script.clone(),
            content: script,
            mode: 0o640,
        });
        post_actions.push(HostAction::Exec {
            argv: vec![
                "/usr/bin/sievec".to_string(),
                "-P".to_string(),
                "sieve_extprograms".to_string(),
                "-x".to_string(),
                "+vnd.dovecot.execute".to_string(),
                paths.script,
            ],
            run_as_user: None,
            creates: None,
        });
        post_actions.push(HostAction::Exec {
            argv: vec![
                "/usr/bin/chown".to_string(),
                format!("root:{}", list.account.username),
                paths.binary.clone(),
            ],
            run_as_user: None,
            creates: None,
        });
        post_actions.push(HostAction::Exec {
            argv: vec![
                "/usr/bin/chmod".to_string(),
                "0640".to_string(),
                paths.binary,
            ],
            run_as_user: None,
            creates: None,
        });
    }

    for (domain, group) in domains {
        pre_actions.push(HostAction::EnsureDir {
            path: format!("{dir}/{domain}"),
            mode: 0o750,
            owner: "root".to_string(),
            group,
        });
    }

    Ok(SieveExecuteRenderBundle {
        files,
        pre_actions,
        post_actions,
        execute: !inp.lists.is_empty(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::profile_for_supported_os;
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

    fn sample_account_ref() -> AccountRef {
        AccountRef {
            username: "alice".to_string(),
            uid: 20_000,
            gid: 20_000,
            home: "/home/alice".to_string(),
        }
    }

    #[test]
    fn dovecot_policy_sieve_conf_toggles_execute_extprograms() {
        let os = sample_os();
        let plain = render_dovecot_policy_sieve_conf(&os, false).unwrap();
        assert_eq!(plain.path, "/etc/dovecot/conf.d/95-xpanel-sieve.conf");
        assert!(
            plain
                .content
                .contains("sieve_before2 = /etc/dovecot/xpanel/sieve/%Ld/%Ln.boxtrapper.sieve")
        );
        assert!(!plain.content.contains("sieve_execute_bin_dir"));

        let exec = render_dovecot_policy_sieve_conf(&os, true).unwrap();
        assert!(exec.content.contains("sieve_plugins = sieve_extprograms"));
        assert!(
            exec.content
                .contains("sieve_global_extensions = +vnd.dovecot.execute")
        );
        assert!(
            exec.content
                .contains("sieve_execute_bin_dir = /usr/local/sbin/xpanel-sieve-execute")
        );
    }

    #[test]
    fn render_boxtrapper_produces_execute_pipe_script_and_actions() {
        let os = sample_os();
        let bundle = render_boxtrapper(
            &os,
            Some(&BoxTrapperRenderInput {
                program: "#!/bin/sh\nexit 1\n".to_string(),
                mailboxes: vec![BoxTrapperMailbox {
                    address: "info@example.com".to_string(),
                    account: sample_account_ref(),
                    rules: BoxTrapperRules {
                        mailbox: "info@example.com".to_string(),
                        store: "/home/alice/mail/example.com/info/boxtrapper".to_string(),
                        extra_addresses: vec![],
                        display_name: "Info".to_string(),
                        retention_days: 14,
                        spam_bypass: Some(5),
                        auto_allow_sent: true,
                        allow_by_association: false,
                        daily_notices: 1,
                        templates: BoxTrapperTemplates {
                            verify: BoxTrapperTemplate {
                                subject: "Verify".to_string(),
                                body: "Reply".to_string(),
                            },
                            released: BoxTrapperTemplate {
                                subject: "Released".to_string(),
                                body: "Delivered".to_string(),
                            },
                            failed: BoxTrapperTemplate {
                                subject: "Failed".to_string(),
                                body: "Failed".to_string(),
                            },
                            deny: BoxTrapperTemplate {
                                subject: "Denied".to_string(),
                                body: "Denied".to_string(),
                            },
                        },
                    },
                    forward: vec!["copy@example.com".to_string()],
                }],
            }),
        )
        .unwrap();

        assert!(bundle.execute);
        let prog = bundle
            .files
            .iter()
            .find(|f| f.path == BOXTRAPPER_PROGRAM)
            .unwrap();
        assert_eq!(prog.mode, 0o755);
        let script = bundle
            .files
            .iter()
            .find(|f| f.path == "/etc/dovecot/xpanel/sieve/example.com/info.boxtrapper.sieve")
            .unwrap();
        assert_eq!(script.mode, 0o640);
        assert!(
            script
                .content
                .contains("require [\"vnd.dovecot.execute\", \"variables\", \"copy\"];")
        );
        assert!(script.content.contains("if execute :pipe :output \"boxtrapper\" \"xpanel-boxtrapper\" [\"filter\", \"/etc/dovecot/xpanel/sieve/example.com/info.boxtrapper.json\"]"));
        assert!(
            script
                .content
                .contains("redirect :copy \"copy@example.com\";")
        );
        assert_eq!(bundle.post_actions.len(), 3);
    }

    #[test]
    fn render_list_gate_validates_gate_and_renders_execute_pipe() {
        let os = sample_os();
        let gate_addr = "r0123456789abcdef0123@a0123456789abcdef.autoreply.xpanel.invalid";
        let bundle = render_list_gate(
            &os,
            Some(&ListGateRenderInput {
                program: "#!/bin/sh\nexit 1\n".to_string(),
                lists: vec![ListGateList {
                    gate: gate_addr.to_string(),
                    account: sample_account_ref(),
                    rules: ListGateRules {
                        address: "team@example.com".to_string(),
                        store: "/home/alice/mail/example.com/team/listgate".to_string(),
                        members: vec!["a@example.com".to_string()],
                        moderators: vec!["mod@example.com".to_string()],
                        moderated_members: vec![],
                        posting: ListPostingPolicy::Members,
                        non_member_action: ListPostingAction::Hold,
                        member_action: ListPostingAction::Hold,
                        accept_senders: vec![],
                        hold_senders: vec![],
                        reject_senders: vec![],
                        discard_senders: vec![],
                        max_message_kb: 1024,
                        notify_moderators: true,
                        notify_sender: false,
                        retention_days: 7,
                    },
                }],
            }),
        )
        .unwrap();

        assert!(bundle.execute);
        let prog = bundle
            .files
            .iter()
            .find(|f| f.path == LIST_GATE_PROGRAM)
            .unwrap();
        assert_eq!(prog.mode, 0o755);
        let script = bundle
            .files
            .iter()
            .find(|f| f.path == "/etc/dovecot/xpanel/sieve/a0123456789abcdef.autoreply.xpanel.invalid/r0123456789abcdef0123.sieve")
            .unwrap();
        assert!(
            script
                .content
                .contains("require [\"vnd.dovecot.execute\"];")
        );
        assert!(script.content.contains("if execute :pipe \"xpanel-list-gate\" [\"filter\", \"/etc/dovecot/xpanel/sieve/a0123456789abcdef.autoreply.xpanel.invalid/r0123456789abcdef0123.list.json\"]"));

        assert!(
            render_list_gate(
                &os,
                Some(&ListGateRenderInput {
                    program: "#!/bin/sh\nexit 1\n".to_string(),
                    lists: vec![ListGateList {
                        gate: "not-a-hidden-gate@example.com".to_string(),
                        account: sample_account_ref(),
                        rules: ListGateRules {
                            address: "team@example.com".to_string(),
                            store: "/home/alice/mail/example.com/team/listgate".to_string(),
                            members: vec![],
                            moderators: vec![],
                            moderated_members: vec![],
                            posting: ListPostingPolicy::Open,
                            non_member_action: ListPostingAction::Discard,
                            member_action: ListPostingAction::Hold,
                            accept_senders: vec![],
                            hold_senders: vec![],
                            reject_senders: vec![],
                            discard_senders: vec![],
                            max_message_kb: 0,
                            notify_moderators: false,
                            notify_sender: false,
                            retention_days: 0,
                        },
                    }],
                }),
            )
            .is_err()
        );
    }
}
