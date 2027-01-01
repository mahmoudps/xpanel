//! Mail service configuration renderers of the account-home model: the Dovecot conf.d files,
//! the managed Postfix main.cf and master.cf blocks with their outbound IP transports, and the
//! Sieve check of staged scripts.

use std::collections::BTreeMap;
use xpanel_core::{OsFamily, Result};

use crate::RenderedFile;
use crate::time_util::parse_iso_millis;
use crate::types::{Certificate, CertificateSource, ConfigTest, DovecotSyntax, XpanelOsProfile};
use crate::validate::{
    assert_abs_path, assert_line, canonical_ipv4, canonical_ipv6, normalize_hosted_email,
    normalize_hostname,
};
use crate::web::{cert_covers, cert_paths, names_cover};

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

/// The lowercased login, its domain and its local part in the variables of `syntax`.
fn login_variables(syntax: DovecotSyntax) -> [&'static str; 3] {
    match syntax {
        DovecotSyntax::Unnamed => ["%Lu", "%Ld", "%Ln"],
        DovecotSyntax::Named => [
            "%{user | lower}",
            "%{user | domain | lower}",
            "%{user | username | lower}",
        ],
    }
}

/// The userdb fields of one mailbox passwd-file line: its maildir, then its quota in MiB or no
/// limit.
pub fn dovecot_userdb_fields(os: &XpanelOsProfile, maildir: &str, quota_mb: Option<u64>) -> String {
    match os.dovecot_syntax() {
        DovecotSyntax::Unnamed => {
            let quota =
                quota_mb.map_or_else(|| "bytes=0".to_string(), |mb| format!("storage={mb}M"));
            format!("userdb_mail=maildir:{maildir} userdb_quota_rule=*:{quota}")
        }
        // The INBOX path is the maildir itself, as in 2.3: the distribution's /var/mail INBOX
        // would otherwise stay, and an empty one puts INBOX in a .INBOX folder.
        DovecotSyntax::Named => {
            let quota = quota_mb.map_or_else(|| "unlimited".to_string(), |mb| format!("{mb}M"));
            format!(
                "userdb_mail_driver=maildir userdb_mail_path={maildir} userdb_mail_inbox_path={maildir} userdb_quota_storage_size={quota}"
            )
        }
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

/// The `transport_maps` entry that keeps the mail of an account in the queue while a live transfer
/// takes its last changes. It holds what a program of this server sends, which no check of a
/// recipient sees.
pub fn waiting_domain_transport(domain: &str) -> String {
    format!("{domain}\tretry:4.2.1 the account is being moved")
}

/// `old_hashes`: a mailbox of this server still holds an MD5-crypt hash. Dovecot 2.4 checks one
/// only with `auth_allow_weak_schemes`, which concerns stored hashes and no way of signing in.
/// `fronts` are the servers that pass mail programs on to this one, such as the old server of a moved
/// account: Dovecot takes the program's own address from them.
pub fn render_dovecot_auth_conf(
    os: &XpanelOsProfile,
    old_hashes: bool,
    fronts: &[String],
) -> Result<RenderedFile> {
    let syntax = os.dovecot_syntax();
    let cleartext = match syntax {
        DovecotSyntax::Unnamed => "disable_plaintext_auth = yes",
        DovecotSyntax::Named => "auth_allow_cleartext = no",
    };
    let weak = if old_hashes && syntax == DovecotSyntax::Named {
        "auth_allow_weak_schemes = yes\n"
    } else {
        ""
    };
    let fronts = if fronts.is_empty() {
        String::new()
    } else {
        format!("login_trusted_networks = {}\n", fronts.join(" "))
    };
    let [user, _, _] = login_variables(syntax);
    Ok(root_conf(
        format!("{}/10-auth.conf", dovecot_conf_d(os)?),
        format!(
            "# managed by xPanel: disable the distribution PAM passdb
# Mailbox passdb and userdb are owned by conf.d/11-xpanel-mailboxes.conf.
{cleartext}
{weak}{fronts}auth_mechanisms = plain login
auth_username_format = {user}
auth_username_chars = abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ01234567890.-_@\n"
        ),
    ))
}

/// Single owner of the mailbox passdb and userdb (one passwd file per domain, each line giving the
/// account uid, gid and home), the Postfix SASL socket and LMTP delivery.
pub fn render_dovecot_mailbox_conf(
    os: &XpanelOsProfile,
    postmaster: &str,
    tls: Option<&MailTls>,
    names: &[MailName],
) -> Result<RenderedFile> {
    let dovecot_dir = assert_abs_path("dovecot dir", &os.paths.dovecot_dir)?;
    let postmaster = assert_line("postmaster address", postmaster, 254)?;
    let syntax = os.dovecot_syntax();
    let pair = |tls: &MailTls, indent: &str| -> Result<String> {
        let (cert, key) = (
            assert_abs_path("TLS certificate", &tls.cert_file)?,
            assert_abs_path("TLS key", &tls.key_file)?,
        );
        Ok(match syntax {
            DovecotSyntax::Unnamed => {
                format!("{indent}ssl_cert = <{cert}\n{indent}ssl_key = <{key}\n")
            }
            DovecotSyntax::Named => format!(
                "{indent}ssl_server_cert_file = {cert}\n{indent}ssl_server_key_file = {key}\n"
            ),
        })
    };
    let tls = match tls {
        Some(own) => {
            let mut out = format!("ssl = required\n{}\n", pair(own, "")?);
            for name in names {
                let host = crate::validate::normalize_hostname(&name.name, "mail name")?;
                out += &format!("local_name {host} {{\n{}}}\n", pair(&name.tls, "  ")?);
            }
            out + if names.is_empty() { "" } else { "\n" }
        }
        None => String::new(),
    };
    let [user, domain, _] = login_variables(syntax);
    let passwd = format!("{dovecot_dir}/xpanel/domains/{domain}.passwd");
    // The key of a device password is the address and the digest of what was typed: one
    // lookup for any number of devices, and a removed line refuses the next login with no reload.
    let app = format!("{dovecot_dir}/{APP_PASSWORDS}");
    let (databases, vsz_limit) = match syntax {
        DovecotSyntax::Unnamed => (
            format!(
                "passdb {{
  driver = passwd-file
  args = username_format={user}/%{{sha256:password}} {app}
  result_success = return-ok
}}

passdb {{
  driver = passwd-file
  args = username_format={user} {passwd}
  result_success = return-ok
}}

userdb {{
  driver = passwd-file
  args = username_format={user} {passwd}
}}"
            ),
            "0",
        ),
        DovecotSyntax::Named => (
            format!(
                "passdb app-passwords {{
  driver = passwd-file
  passwd_file_path = {app}
  auth_username_format = {user}/%{{password | sha256}}
  result_success = return-ok
}}

passdb passwd-file {{
  passwd_file_path = {passwd}
  result_success = return-ok
}}

userdb passwd-file {{
  passwd_file_path = {passwd}
}}"
            ),
            "unlimited",
        ),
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

{tls}{databases}

service auth {{
  unix_listener /var/spool/postfix/private/auth {{
    mode = 0660
    user = postfix
    group = postfix
  }}
}}

service lmtp {{
  vsz_limit = {vsz_limit}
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

/// The device passwords of every mailbox, below the Dovecot folder.
pub const APP_PASSWORDS: &str = "xpanel/app-passwords.passwd";
/// The access rules of each mailbox that others share with, below the Dovecot folder.
pub const SHARE_RULES: &str = "xpanel/shares";

/// The line of one device password; `digest` is its SHA-256 in lowercase hexadecimal, `proxy`
/// the fields that pass the login on to the server the account moved to.
pub fn dovecot_app_password_line(address: &str, digest: &str, proxy: Option<&str>) -> String {
    let proxy = proxy.map_or_else(String::new, |fields| {
        format!("::::::{}", fields.trim_start())
    });
    format!("{address}/{digest}:{{SHA256.HEX}}{digest}{proxy}")
}

/// One folder tree of another mailbox: its maildir and the name it is shown as.
pub struct DovecotShare<'a> {
    pub maildir: String,
    pub name: &'a str,
}

/// The userdb fields that show `shares` to a mailbox, which reads them with the rights of `rules`.
/// The names of the namespaces stand in one field: a second one would replace the first.
pub fn dovecot_share_fields(
    os: &XpanelOsProfile,
    shares: &[DovecotShare<'_>],
    rules: &str,
) -> String {
    let names: Vec<String> = (1..=shares.len()).map(|n| format!("share{n}")).collect();
    let (list, acl) = match os.dovecot_syntax() {
        DovecotSyntax::Unnamed => ("userdb_namespace=", format!("userdb_acl=vfile:{rules}")),
        DovecotSyntax::Named => (
            "userdb_namespace+=",
            format!("userdb_acl_driver=vfile userdb_acl_global_path={rules}"),
        ),
    };
    let mut out = format!("{list}{} {acl}", names.join(","));
    for (id, share) in names.iter().zip(shares) {
        let at = format!("userdb_namespace/{id}");
        let place = match os.dovecot_syntax() {
            DovecotSyntax::Unnamed => format!("{at}/location=maildir:{}", share.maildir),
            DovecotSyntax::Named => format!(
                "{at}/mail_driver=maildir {at}/mail_path={0} {at}/mail_inbox_path={0}",
                share.maildir
            ),
        };
        out += &format!(
            " {at}/type=public {at}/separator=. {at}/prefix={SHARED_PREFIX}{}. {at}/subscriptions=no {place}",
            share.name
        );
    }
    out
}

/// Where a mailbox finds what others share with it.
pub const SHARED_PREFIX: &str = "Shared.";

/// The rules of one shared tree: `folder` and what is below it, or the whole mailbox. A folder
/// without a rule is neither listed nor opened.
pub fn dovecot_share_rules(name: &str, folder: Option<&str>, rights: &str) -> String {
    let top = format!("{SHARED_PREFIX}{name}");
    match folder {
        // The inbox is the top of the tree and has the other folders below it.
        Some("INBOX") => format!("\"{top}\" anyone {rights}\n"),
        Some(folder) => {
            format!("\"{top}.{folder}\" anyone {rights}\n\"{top}.{folder}.*\" anyone {rights}\n")
        }
        None => format!("\"{top}\" anyone {rights}\n\"{top}.*\" anyone {rights}\n"),
    }
}

/// Loads the access rules, on a server where a mailbox is shared. It comes before the plugins of
/// the protocols in 99.
pub fn render_dovecot_shares_conf(os: &XpanelOsProfile) -> Result<RenderedFile> {
    let plugin = match os.dovecot_syntax() {
        DovecotSyntax::Unnamed => "mail_plugins = $mail_plugins acl\n",
        DovecotSyntax::Named => "mail_plugins {\n  acl = yes\n}\n",
    };
    Ok(root_conf(
        format!("{}/97-xpanel-shares.conf", dovecot_conf_d(os)?),
        format!("# managed by xPanel: mailboxes shared inside an account\n{plugin}"),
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
const SIEVE_EXECUTE_SETTINGS: &str = "sieve_execute_bin_dir = /usr/local/sbin/xpanel-sieve-execute
sieve_execute_input_eol = lf
sieve_execute_exec_timeout = 30s\n";

/// Pigeonhole settings for LMTP delivery: the mailbox spam policy and BoxTrapper run before the
/// mailbox's own script. `execute` adds the external programs BoxTrapper and list gates call.
/// The sieve plugin itself is loaded for LMTP by conf.d/99-xpanel-quota.conf.
pub fn render_dovecot_sieve_conf(os: &XpanelOsProfile, execute: bool) -> Result<RenderedFile> {
    let sieve_dir = mailbox_policy_sieve_dir(os)?;
    let syntax = os.dovecot_syntax();
    let [_, d, n] = login_variables(syntax);
    let limits = format!(
        "sieve_max_script_size = 1M
sieve_max_actions = 32
sieve_max_redirects = {MAX_SIEVE_REDIRECTS}
sieve_vacation_min_period = 1h\n"
    );
    let content = match syntax {
        DovecotSyntax::Unnamed => {
            let indent =
                |text: &str| -> String { text.lines().map(|l| format!("  {l}\n")).collect() };
            let extra = if execute {
                indent(&format!(
                    "sieve_plugins = sieve_extprograms\nsieve_global_extensions = +vnd.dovecot.execute\n{SIEVE_EXECUTE_SETTINGS}"
                ))
            } else {
                String::new()
            };
            format!(
                "plugin {{
  sieve = file:~/mail/{d}/{n}/sieve;active=~/mail/{d}/{n}/.dovecot.sieve
  sieve_before = {sieve_dir}/{d}/{n}.sieve
  sieve_before2 = {sieve_dir}/{d}/{n}.boxtrapper.sieve
  sieve_extensions = +vacation-seconds
{}{extra}}}\n",
                indent(&limits)
            )
        }
        // Before scripts of one type run in precedence order, lowest first.
        DovecotSyntax::Named => {
            let extra = if execute {
                format!(
                    "sieve_plugins {{\n  sieve_extprograms = yes\n}}\nsieve_global_extensions {{\n  vnd.dovecot.execute = yes\n}}\n{SIEVE_EXECUTE_SETTINGS}"
                )
            } else {
                String::new()
            };
            format!(
                "sieve_script personal {{
  path = ~/mail/{d}/{n}/sieve
  active_path = ~/mail/{d}/{n}/.dovecot.sieve
}}

sieve_script xpanel-policy {{
  type = before
  path = {sieve_dir}/{d}/{n}.sieve
  precedence = 1
}}

sieve_script xpanel-boxtrapper {{
  type = before
  path = {sieve_dir}/{d}/{n}.boxtrapper.sieve
  precedence = 2
}}

sieve_extensions {{
  vacation-seconds = yes
}}
{limits}{extra}"
            )
        }
    };
    Ok(root_conf(
        format!("{}/95-xpanel-sieve.conf", dovecot_conf_d(os)?),
        format!(
            "# managed by xPanel: Sieve during delivery, mailbox spam policy before the mailbox's own filters\n{content}"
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
    let content = match os.dovecot_syntax() {
        DovecotSyntax::Unnamed => {
            "mail_plugins = $mail_plugins fts fts_xapian

plugin {
  fts = xapian
  fts_xapian = partial=3 full=20
  fts_autoindex = no
}\n"
        }
        // Dovecot 2.4 searches only with a language; the one default language skips detection.
        DovecotSyntax::Named => {
            "mail_plugins {
  fts = yes
  fts_xapian = yes
}

fts xapian {
}
fts_xapian_partial = 3
fts_autoindex = no

language en {
  default = yes
}\n"
        }
    };
    Ok(root_conf(
        format!("{}/96-xpanel-fts.conf", dovecot_conf_d(os)?),
        format!("# managed by xPanel: full text search\n{content}"),
    ))
}

/// The count quota, then the per-protocol settings. Dovecot 2.3 expands `$mail_plugins` inside a
/// protocol filter when it reads that line, so both filters live in this last conf.d file, after
/// every global `mail_plugins` line (quota here, fts in 96): LMTP delivery loads quota and sieve.
/// Debian's Dovecot 2.4 strips the domain from LMTP logins in its 20-lmtp.conf, for its
/// /etc/passwd userdb; the mailbox passwd files hold full addresses, so LMTP keeps it here.
pub fn render_dovecot_quota_conf(os: &XpanelOsProfile) -> Result<RenderedFile> {
    let content = match os.dovecot_syntax() {
        DovecotSyntax::Unnamed => {
            "# managed by xPanel: count quota with virtual sizes and read compressed mail that came from another
# server, then the plugins of each protocol
mail_plugins = $mail_plugins quota zlib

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
        }
        DovecotSyntax::Named => {
            "# managed by xPanel: count quota with virtual sizes and read compressed mail that came from another
# server, then the settings of each protocol
mail_plugins {
  quota = yes
  mail_compress = yes
}

protocol imap {
  mail_plugins {
    imap_quota = yes
  }
}

protocol lmtp {
  auth_username_format = %{user | lower}
  mail_plugins {
    sieve = yes
  }
}

quota \"User quota\" {
  driver = count
}\n"
        }
    };
    Ok(root_conf(
        format!("{}/99-xpanel-quota.conf", dovecot_conf_d(os)?),
        content.to_string(),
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

/// What Postfix listens on. It reads these settings only when it starts.
pub fn listen_settings(main_cf: &str) -> [Option<&str>; 2] {
    ["inet_interfaces", "inet_protocols"].map(|key| {
        main_cf
            .lines()
            .filter_map(|line| line.split_once('='))
            .filter(|(name, _)| name.trim_end() == key)
            .map(|(_, value)| value.trim())
            .next_back()
    })
}

/// The addresses and ports of master.cf. A reload opens the new ones before it closes the old, so
/// a port that moves from the loopback address to every address stops Postfix.
pub fn listen_services(master_cf: &str) -> Vec<&str> {
    master_cf
        .lines()
        .filter(|line| !line.starts_with(|c: char| c == '#' || c.is_whitespace()))
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let service = words.next()?;
            (words.next() == Some("inet")).then_some(service)
        })
        .collect()
}

/// main.cf merge: the block replaces any earlier setting of the same parameter, including
/// that setting's continuation lines. The package of Enterprise Linux listens on the loopback
/// addresses only: its file is opened to all when it gets the block, and what an administrator
/// sets later stays.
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
        let line = match line.strip_prefix(SHADOWED_PREFIX).unwrap_or(line) {
            "inet_interfaces = localhost\n" if block.is_none() => "inet_interfaces = all\n",
            line => line,
        };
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

/// The names customers give their mail programs for a domain with mailboxes.
pub fn mail_names(domain: &str) -> [String; 5] {
    let under = |label: &str| format!("{label}.{domain}");
    [
        domain.to_owned(),
        under("mail"),
        under("smtp"),
        under("imap"),
        under("pop"),
    ]
}

/// A name of a customer and the pair a mail program gets that connects to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailName {
    pub name: String,
    pub tls: MailTls,
}

/// The certificate the panel serves on its own names, one that mail programs trust.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelCertificate {
    pub names: Vec<String>,
    pub not_after: String,
    pub files: MailTls,
}

/// The file pair of the certificate mail programs get for a name: the one that covers
/// it and lasts longest among the panel's own and the issued or uploaded ones. An expired one is
/// skipped, and a self-signed one too, since mail programs refuse it.
pub fn mail_hostname_tls(
    hostname: &str,
    certs: &[Certificate],
    panel: Option<&PanelCertificate>,
    now_ms: i64,
) -> Option<MailTls> {
    if !hostname.contains('.') {
        return None;
    }
    let stored = certs
        .iter()
        .filter(|c| c.source != CertificateSource::SelfSigned && cert_covers(c, hostname))
        .filter_map(|c| {
            let (cert_file, key_file) = cert_paths(&c.id).ok()?;
            let files = MailTls {
                cert_file,
                key_file,
            };
            Some((parse_iso_millis(&c.not_after)?, files))
        });
    let panel = panel
        .filter(|p| names_cover(&p.names, hostname))
        .and_then(|p| Some((parse_iso_millis(&p.not_after)?, p.files.clone())));
    // Of two that end together the last one is taken: the panel's, which renews by itself.
    stored
        .chain(panel)
        .filter(|(expires, _)| *expires > now_ms)
        .max_by_key(|(expires, _)| *expires)
        .map(|(_, files)| files)
}

/// Says that no certificate covers the server's host name, what that means for mail programs, and
/// the step that ends it. `served` is a name of a customer that has a certificate: without one the
/// ports mail programs send through are closed. `panel` is the panel's own name, and `certified`
/// says that its trusted certificate exists.
pub fn host_name_untrusted(
    hostname: &str,
    served: Option<&str>,
    panel: Option<&str>,
    certified: bool,
) -> String {
    let state = match served {
        Some(served) => format!(
            "Mail programs work with the mail names that have a trusted certificate, such as {served}, and refuse the server's own name: no trusted certificate covers its host name, which is {hostname}"
        ),
        None => format!(
            "Mail programs outside this server cannot send yet: ports 587 and 465 stay closed to them until a trusted certificate covers mail.<domain> of a domain with mailboxes, which AutoSSL orders where that name points to this server, or the server's host name, which is {hostname}"
        ),
    };
    let name = panel.unwrap_or(hostname);
    if !name.contains('.') {
        format!(
            "{state}. That is not a full name: set one like server.example.com on the page \"Set up this server\" of xWHM"
        )
    } else if certified {
        format!(
            "{state}. Make {name}, the panel's own name, the host name on the page \"Set up this server\" of xWHM, and the reverse DNS name of the server's address too"
        )
    } else if hostname == name {
        format!(
            "{state}. Point {name} to this server, then run this command, which gets the panel a certificate that mail uses too: xpanel-ctl tls apply --management-hostname={name} --management-address=<public address> --accept-acme-terms"
        )
    } else {
        format!(
            "{state}. Make {name}, the panel's own name, the host name on the page \"Set up this server\" of xWHM, and the reverse DNS name of the server's address too. Then point {name} to this server and run this command, which gets the panel a certificate that mail uses too: xpanel-ctl tls apply --management-hostname={name} --management-address=<public address> --accept-acme-terms"
        )
    }
}

/// Starts Postfix after Dovecot, which no package does. Postfix asks Dovecot who may send: a mail
/// program that connects before Dovecot answers makes Postfix hold the port back for a minute.
/// The Postfix of Debian 12 and of Ubuntu before 26.04 runs as an instance of `postfix@.service`.
pub fn postfix_order_dropins(os: &XpanelOsProfile) -> Vec<RenderedFile> {
    let units: &[&str] = match os.family {
        OsFamily::Rhel => &["postfix"],
        _ => &["postfix", "postfix@"],
    };
    let dropin = |unit: &&str| {
        root_conf(
            format!("/etc/systemd/system/{unit}.service.d/90-xpanel-order.conf"),
            "# Managed by xPanel. Changes are overwritten on the next config generation.\n[Unit]\nAfter=dovecot.service\n".to_owned(),
        )
    };
    units.iter().map(dropin).collect()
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
    /// The names of customers with a certificate of their own.
    pub names: Vec<MailName>,
    pub outbound: Option<OutboundTransports>,
    /// Remote SMTP servers (canonical addresses or networks) exempt from the client limits.
    pub limit_exceptions: Vec<String>,
    /// Saved server mail policy parameters; each replaces the block's own value of its key.
    pub policy: Vec<(String, String)>,
    /// The server mail policy's own master.cf lines.
    pub policy_master: Vec<String>,
    /// Whether a domain ends its messages with a footer.
    pub footers: bool,
    /// The spam filter's milter, listed after OpenDKIM.
    pub spam_milter: Option<String>,
    /// The certificate every smtpd service presents in place of the hostname certificate.
    pub smtp_tls: Option<MailTls>,
    /// The certificate of the mail-client ports 587 and 465.
    pub submission_tls: Option<MailTls>,
}

/// The certificates of customers' names, in Postfix's folder of maps.
const TLS_NAMES: &str = "tls_names";

/// One line per name: the name, its key and its chain. Postfix reads the keys as root.
pub fn render_postfix_tls_names(os: &XpanelOsProfile, names: &[MailName]) -> Result<RenderedFile> {
    let mut content = "# managed by xPanel: certificates of customers' mail names\n".to_owned();
    for name in names {
        content += &format!(
            "{} {} {}\n",
            crate::validate::normalize_hostname(&name.name, "mail name")?,
            assert_abs_path("TLS key", &name.tls.key_file)?,
            assert_abs_path("TLS certificate", &name.tls.cert_file)?,
        );
    }
    Ok(RenderedFile {
        path: format!("{}/{TLS_NAMES}", postfix_maps_dir(os)?),
        content,
        mode: 0o600,
    })
}

const OPENDKIM_MILTER: &str = "local:opendkim/opendkim.sock";
/// The socket of the footers' service, seen from the mail queue's folder.
const FOOTER_MILTER: &str = "local:xpanel/footers.sock";
/// The footer of each domain that has one: `{ "<domain>": "<text>" }`.
pub const FOOTERS: &str = "/etc/postfix/xpanel/footers.json";

/// The programs that see each message, in their order: a footer comes before the signature over it.
fn milters(o: &PostfixMailOptions, leaving: bool) -> Result<Vec<&str>> {
    let footers = (o.footers && leaving).then_some(FOOTER_MILTER);
    let spam = o.spam_milter.as_deref();
    let spam = spam
        .map(|m| assert_line("spam milter", m, 128))
        .transpose()?;
    Ok(footers
        .into_iter()
        .chain([OPENDKIM_MILTER])
        .chain(spam)
        .collect())
}

fn postfix_maps_dir(os: &XpanelOsProfile) -> Result<String> {
    Ok(format!(
        "{}/xpanel",
        assert_abs_path("postfix dir", &os.paths.postfix_dir)?
    ))
}

/// main.cf: virtual mailbox maps and LMTP delivery. Port 25 never offers AUTH; sender ownership
/// is enforced on submission. `tls` adds the hostname certificate for every smtpd, `names` those of
/// customers and `outbound` the sender-dependent transport map.
pub fn local_delivery_main_block(os: &XpanelOsProfile, o: &PostfixMailOptions) -> Result<String> {
    let maps = postfix_maps_dir(os)?;
    let hostname = assert_line("myhostname", &o.hostname, 253)?;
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
        ("smtpd_milters", milters(o, false)?.join(", ")),
        ("non_smtpd_milters", milters(o, true)?.join(", ")),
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
    if !o.names.is_empty() {
        lines.push((
            "tls_server_sni_maps".to_string(),
            format!("texthash:{maps}/{TLS_NAMES}"),
        ));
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
    let leaving = o.footers.then(|| milters(o, true)).transpose()?;
    let leaving = leaving.map(|m| format!("  -o smtpd_milters={}", m.join(",")));
    let service = |listen: &str, name: &str, level: &str| -> Vec<String> {
        let lines = [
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
        ];
        lines.into_iter().chain(leaving.clone()).collect()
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
    lines.extend(o.policy_master.iter().cloned());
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

/// aliases(5) without the managed block, or `None` when it has none.
pub fn strip_system_aliases(existing: &str) -> Option<RenderedFile> {
    let begin = existing.find(ALIASES_BEGIN)?;
    let mut end = begin + existing[begin..].find(ALIASES_END)? + ALIASES_END.len();
    if existing[end..].starts_with('\n') {
        end += 1;
    }
    Some(root_conf(
        SYSTEM_ALIASES_PATH.to_string(),
        format!("{}{}", &existing[..begin], &existing[end..]),
    ))
}

/// aliases(5) with one managed block for root, nobody and the panel user: their distribution
/// lines are replaced, every other line stays byte for byte, and a user without a forward keeps
/// no line at all.
pub fn render_system_aliases(forwards: &serde_json::Value, previous: Option<&str>) -> RenderedFile {
    let previous = previous.unwrap_or("");
    let outside =
        strip_system_aliases(previous).map_or_else(|| previous.to_string(), |file| file.content);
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
    fn a_guest_reads_a_shared_mailbox_through_its_own_record() {
        let shares = [
            DovecotShare {
                maildir: "~/mail/a.test/sales.team".into(),
                name: "sales-team",
            },
            DovecotShare {
                maildir: "~/mail/a.test/omar".into(),
                name: "omar",
            },
        ];
        let old = dovecot_share_fields(&sample_os(), &shares, "/etc/dovecot/xpanel/shares/ann");
        assert!(old.starts_with(
            "userdb_namespace=share1,share2 userdb_acl=vfile:/etc/dovecot/xpanel/shares/ann userdb_namespace/share1/type=public "
        ), "{old}");
        assert!(old.contains(" userdb_namespace/share2/prefix=Shared.omar. userdb_namespace/share2/subscriptions=no userdb_namespace/share2/location=maildir:~/mail/a.test/omar"));
        let new = dovecot_share_fields(&trixie_os(), &shares, "/r");
        assert!(
            new.starts_with(
                "userdb_namespace+=share1,share2 userdb_acl_driver=vfile userdb_acl_global_path=/r "
            ),
            "{new}"
        );
        assert!(new.ends_with("userdb_namespace/share2/mail_path=~/mail/a.test/omar userdb_namespace/share2/mail_inbox_path=~/mail/a.test/omar"));
        assert_eq!(
            dovecot_share_rules("omar", Some("Old Orders"), "lr"),
            "\"Shared.omar.Old Orders\" anyone lr\n\"Shared.omar.Old Orders.*\" anyone lr\n"
        );
        assert_eq!(
            dovecot_share_rules("omar", Some("INBOX"), "lr"),
            "\"Shared.omar\" anyone lr\n"
        );
        assert_eq!(
            dovecot_app_password_line("a@a.test", "00ff", Some(" proxy=y host=192.0.2.1")),
            "a@a.test/00ff:{SHA256.HEX}00ff::::::proxy=y host=192.0.2.1"
        );
    }

    #[test]
    fn dovecot_conf_files_take_over_the_distribution_paths() {
        let os = sample_os();
        let auth =
            render_dovecot_auth_conf(&os, true, &["192.0.2.4".into(), "2001:db8::/64".into()])
                .unwrap();
        assert!(
            !auth.content.contains("weak"),
            "Dovecot 2.3 has no such setting"
        );
        assert_eq!(auth.path, "/etc/dovecot/conf.d/10-auth.conf");
        assert!(
            auth.content
                .contains("\nlogin_trusted_networks = 192.0.2.4 2001:db8::/64\n")
        );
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
            .find("mail_plugins = $mail_plugins quota zlib\n")
            .unwrap();
        let lmtp = quota
            .content
            .find("protocol lmtp {\n  mail_plugins = $mail_plugins sieve\n}")
            .unwrap();
        assert!(global < lmtp);
        let mailbox =
            render_dovecot_mailbox_conf(&os, "postmaster@srv.example.test", None, &[]).unwrap();
        assert!(!mailbox.content.contains("ssl"));
        let tls = MailTls {
            cert_file: "/etc/xpanel/ssl/c/fullchain.pem".to_string(),
            key_file: "/etc/xpanel/ssl/c/privkey.pem".to_string(),
        };
        let secured =
            render_dovecot_mailbox_conf(&os, "postmaster@srv.example.test", Some(&tls), &[])
                .unwrap();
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

    fn trixie_os() -> XpanelOsProfile {
        profile_for_supported_os(&SupportedOs {
            family: OsFamily::Debian,
            id: SupportedOsId::Debian,
            version_id: "13".to_string(),
            major: 13,
            codename: "trixie".to_string(),
        })
        .unwrap()
    }

    #[test]
    fn dovecot_files_take_the_named_syntax_where_the_system_ships_it() {
        let os = trixie_os();
        let tls = MailTls {
            cert_file: "/etc/xpanel/ssl/c/fullchain.pem".to_string(),
            key_file: "/etc/xpanel/ssl/c/privkey.pem".to_string(),
        };
        let old = render_dovecot_auth_conf(&os, true, &[]).unwrap();
        assert!(old.content.contains("auth_allow_weak_schemes = yes\n"));
        let auth = render_dovecot_auth_conf(&os, false, &[]).unwrap();
        assert!(!auth.content.contains("weak"));
        assert!(auth.content.contains("auth_allow_cleartext = no\n"));
        assert!(
            auth.content
                .contains("auth_username_format = %{user | lower}\n")
        );
        let mailbox =
            render_dovecot_mailbox_conf(&os, "postmaster@srv.example.test", Some(&tls), &[])
                .unwrap();
        assert_eq!(mailbox.path, "/etc/dovecot/conf.d/11-xpanel-mailboxes.conf");
        assert!(mailbox.content.contains(
            "ssl = required\nssl_server_cert_file = /etc/xpanel/ssl/c/fullchain.pem\nssl_server_key_file = /etc/xpanel/ssl/c/privkey.pem\n\npassdb app-passwords {\n  driver = passwd-file\n  passwd_file_path = /etc/dovecot/xpanel/app-passwords.passwd\n  auth_username_format = %{user | lower}/%{password | sha256}\n  result_success = return-ok\n}\n\npassdb passwd-file {\n  passwd_file_path = /etc/dovecot/xpanel/domains/%{user | domain | lower}.passwd\n  result_success = return-ok\n}\n\nuserdb passwd-file {\n  passwd_file_path = /etc/dovecot/xpanel/domains/%{user | domain | lower}.passwd\n}\n"
        ));
        assert!(mailbox.content.contains("  vsz_limit = unlimited\n"));
        let sieve = render_dovecot_sieve_conf(&os, false).unwrap();
        assert!(sieve.content.contains(
            "sieve_script personal {\n  path = ~/mail/%{user | domain | lower}/%{user | username | lower}/sieve\n  active_path = ~/mail/%{user | domain | lower}/%{user | username | lower}/.dovecot.sieve\n}\n"
        ));
        let policy = sieve.content.find("  path = /etc/dovecot/xpanel/sieve/%{user | domain | lower}/%{user | username | lower}.sieve\n  precedence = 1\n").unwrap();
        let boxtrapper = sieve.content.find("  path = /etc/dovecot/xpanel/sieve/%{user | domain | lower}/%{user | username | lower}.boxtrapper.sieve\n  precedence = 2\n").unwrap();
        assert!(policy < boxtrapper);
        assert!(
            sieve
                .content
                .contains("sieve_extensions {\n  vacation-seconds = yes\n}\n")
        );
        assert!(!sieve.content.contains("sieve_execute_bin_dir"));
        let exec = render_dovecot_sieve_conf(&os, true).unwrap();
        assert!(exec.content.contains(
            "sieve_plugins {\n  sieve_extprograms = yes\n}\nsieve_global_extensions {\n  vnd.dovecot.execute = yes\n}\nsieve_execute_bin_dir = /usr/local/sbin/xpanel-sieve-execute\n"
        ));
        let fts = render_dovecot_fts_conf(&os).unwrap();
        assert!(
            fts.content
                .contains("fts xapian {\n}\nfts_xapian_partial = 3\nfts_autoindex = no\n")
        );
        assert!(fts.content.contains("language en {\n  default = yes\n}\n"));
        let quota = render_dovecot_quota_conf(&os).unwrap();
        assert!(quota.content.contains(
            "protocol lmtp {\n  auth_username_format = %{user | lower}\n  mail_plugins {\n    sieve = yes\n  }\n}\n"
        ));
        assert!(
            quota
                .content
                .contains("quota \"User quota\" {\n  driver = count\n}\n")
        );
        // the special-use folders read the same in both syntaxes
        assert_eq!(
            render_dovecot_special_use_conf(&os).unwrap(),
            render_dovecot_special_use_conf(&sample_os()).unwrap()
        );
        for f in [auth, mailbox, sieve, exec, fts, quota] {
            for unnamed in [
                "plugin {",
                "%L",
                "$mail_plugins",
                "args =",
                "passdb {",
                "userdb {",
            ] {
                assert!(!f.content.contains(unnamed), "{}: {unnamed}", f.path);
            }
        }
    }

    #[test]
    fn userdb_fields_name_the_maildir_and_quota_in_the_host_syntax() {
        assert_eq!(
            dovecot_userdb_fields(&sample_os(), "~/mail/a.test/info", Some(256)),
            "userdb_mail=maildir:~/mail/a.test/info userdb_quota_rule=*:storage=256M"
        );
        assert_eq!(
            dovecot_userdb_fields(&sample_os(), "~/mail/a.test/info", None),
            "userdb_mail=maildir:~/mail/a.test/info userdb_quota_rule=*:bytes=0"
        );
        assert_eq!(
            dovecot_userdb_fields(&trixie_os(), "~/mail/a.test/info", Some(256)),
            "userdb_mail_driver=maildir userdb_mail_path=~/mail/a.test/info userdb_mail_inbox_path=~/mail/a.test/info userdb_quota_storage_size=256M"
        );
        assert!(
            dovecot_userdb_fields(&trixie_os(), "~/mail/a.test/info", None)
                .ends_with(" userdb_quota_storage_size=unlimited")
        );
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
    fn a_package_file_that_listens_on_the_loopback_addresses_only_is_opened_once() {
        let package =
            "#inet_interfaces = $myhostname\ninet_interfaces = localhost\ninet_protocols = all\n";
        let taken = replace_main_cf_block(package, "a = 1");
        assert_eq!(listen_settings(package), [Some("localhost"), Some("all")]);
        assert_eq!(listen_settings(&taken), [Some("all"), Some("all")]);
        // Later the line is the administrator's.
        let own = taken.replace("inet_interfaces = all", "inet_interfaces = localhost");
        assert_eq!(replace_main_cf_block(&own, "a = 1"), own);
        // Another address stays from the beginning, and the saved mail policy wins.
        let chosen = replace_main_cf_block("inet_interfaces = 192.0.2.5\n", "a = 1");
        assert_eq!(listen_settings(&chosen), [Some("192.0.2.5"), None]);
        let policy = replace_main_cf_block(package, "inet_interfaces = loopback-only");
        assert_eq!(
            listen_settings(&policy),
            [Some("loopback-only"), Some("all")]
        );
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
            mail_hostname_tls("srv.example.test", &certs, None, now),
            Some(MailTls {
                cert_file: "/etc/xpanel/ssl/wild/fullchain.pem".to_string(),
                key_file: "/etc/xpanel/ssl/wild/privkey.pem".to_string(),
            })
        );
        assert_eq!(mail_hostname_tls("other.test", &certs, None, now), None);
        assert_eq!(mail_hostname_tls("localhost", &certs, None, now), None);

        // The panel's own certificate counts like the stored ones.
        let own = |names: &[&str], not_after: &str| PanelCertificate {
            names: names.iter().map(|n| (*n).to_owned()).collect(),
            not_after: not_after.to_owned(),
            files: MailTls {
                cert_file: "/panel/fullchain.pem".to_owned(),
                key_file: "/panel/privkey.pem".to_owned(),
            },
        };
        let served = |certs: &[Certificate], panel: &PanelCertificate| {
            mail_hostname_tls("srv.example.test", certs, Some(panel), now).map(|t| t.cert_file)
        };
        let names = [
            "srv.example.test",
            "whm.srv.example.test",
            "mail.srv.example.test",
        ];
        let (panel, stored) = ("/panel/fullchain.pem", "/etc/xpanel/ssl/wild/fullchain.pem");
        for (panel_names, until, certs, want) in [
            (&names[..], "2027-07-01T00:00:00Z", &certs[..], Some(panel)),
            (&names[..], "2027-06-01T00:00:00Z", &certs[..], Some(panel)),
            (&names[..], "2027-02-01T00:00:00Z", &certs[..], Some(stored)),
            (&names[..], "2026-11-30T00:00:00Z", &certs[..], Some(stored)),
            (&names[..], "2027-02-01T00:00:00Z", &[], Some(panel)),
            (&names[..], "2026-11-30T00:00:00Z", &[], None),
            (&names[1..], "2027-07-01T00:00:00Z", &[], None),
        ] {
            assert_eq!(
                served(certs, &own(panel_names, until)).as_deref(),
                want,
                "{panel_names:?} until {until}"
            );
        }
    }

    #[test]
    fn postfix_starts_after_dovecot_in_every_unit_that_runs_it() {
        for (release, units) in [
            (
                "ID=debian\nVERSION_ID=\"12\"\n",
                &["postfix", "postfix@"][..],
            ),
            (
                "ID=ubuntu\nVERSION_ID=\"26.04\"\n",
                &["postfix", "postfix@"],
            ),
            ("ID=almalinux\nVERSION_ID=\"9.6\"\n", &["postfix"]),
        ] {
            let os = crate::profile_for_raw(release).unwrap();
            let dropins = postfix_order_dropins(&os);
            let paths: Vec<&str> = dropins.iter().map(|f| f.path.as_str()).collect();
            let want = units
                .iter()
                .map(|u| format!("/etc/systemd/system/{u}.service.d/90-xpanel-order.conf"));
            assert_eq!(paths, want.collect::<Vec<_>>(), "{release}");
            for dropin in &dropins {
                assert!(
                    dropin
                        .content
                        .ends_with("\n[Unit]\nAfter=dovecot.service\n")
                );
            }
        }
    }

    #[test]
    fn an_untrusted_host_name_is_told_with_the_one_step_that_ends_it() {
        let order = "xpanel-ctl tls apply --management-hostname=";
        for (hostname, panel, certified, rename, name) in [
            (
                "srv.example.test",
                Some("panel.example.test"),
                true,
                true,
                None,
            ),
            (
                "srv.example.test",
                Some("panel.example.test"),
                false,
                true,
                Some("panel.example.test"),
            ),
            (
                "whm.example.test",
                Some("example.test"),
                false,
                false,
                Some("example.test"),
            ),
            (
                "srv.example.test",
                None,
                false,
                false,
                Some("srv.example.test"),
            ),
        ] {
            let ordered = name.map(|n| format!("{order}{n} --management-address="));
            for served in [None, Some("mail.a.test")] {
                let said = host_name_untrusted(hostname, served, panel, certified);
                assert_eq!(said.contains("587 and 465 stay closed"), served.is_none());
                assert_eq!(said.contains("such as mail.a.test, and"), served.is_some());
                assert!(said.contains(&format!("which is {hostname}. ")), "{said}");
                assert_eq!(said.contains("Make panel.example.test,"), rename, "{said}");
                assert_eq!(said.contains(order), ordered.is_some(), "{said}");
                assert!(ordered.as_ref().is_none_or(|o| said.contains(o)), "{said}");
            }
        }
        let said = host_name_untrusted("localhost", None, None, false);
        assert!(said.contains("set one like server.example.com"), "{said}");
    }

    #[test]
    fn each_name_of_a_customer_gets_its_own_certificate() {
        let pair = |id: &str| MailTls {
            cert_file: format!("/etc/xpanel/ssl/{id}/fullchain.pem"),
            key_file: format!("/etc/xpanel/ssl/{id}/privkey.pem"),
        };
        let names = ["mail.a.test", "mail.b.test"].map(|name| MailName {
            name: name.to_owned(),
            tls: pair(name),
        });
        let mailboxes = |os: &XpanelOsProfile| {
            render_dovecot_mailbox_conf(os, "postmaster@srv.test", Some(&pair("own")), &names)
                .unwrap()
                .content
        };
        let os = sample_os();
        assert!(mailboxes(&os).contains(
            "ssl_key = </etc/xpanel/ssl/own/privkey.pem\n\nlocal_name mail.a.test {\n  ssl_cert = </etc/xpanel/ssl/mail.a.test/fullchain.pem\n  ssl_key = </etc/xpanel/ssl/mail.a.test/privkey.pem\n}\nlocal_name mail.b.test {\n"
        ));
        assert!(mailboxes(&trixie_os()).contains(
            "local_name mail.b.test {\n  ssl_server_cert_file = /etc/xpanel/ssl/mail.b.test/fullchain.pem\n  ssl_server_key_file = /etc/xpanel/ssl/mail.b.test/privkey.pem\n}\n\npassdb"
        ));

        let map = render_postfix_tls_names(&os, &names).unwrap();
        assert_eq!(
            (map.path.as_str(), map.mode),
            ("/etc/postfix/xpanel/tls_names", 0o600)
        );
        // The key comes first.
        assert!(map.content.ends_with(
            "\nmail.b.test /etc/xpanel/ssl/mail.b.test/privkey.pem /etc/xpanel/ssl/mail.b.test/fullchain.pem\n"
        ));
        let options = PostfixMailOptions {
            hostname: "srv.test".to_owned(),
            tls: Some(pair("own")),
            names: names.to_vec(),
            outbound: None,
            limit_exceptions: vec![],
            policy: vec![],
            policy_master: vec![],
            footers: false,
            spam_milter: None,
            smtp_tls: None,
            submission_tls: None,
        };
        let main = local_delivery_main_block(&os, &options).unwrap();
        assert!(main.contains("tls_server_sni_maps = texthash:/etc/postfix/xpanel/tls_names"));
        let none = PostfixMailOptions {
            names: vec![],
            ..options
        };
        let main = local_delivery_main_block(&os, &none).unwrap();
        assert!(!main.contains("tls_server_sni_maps"));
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
            names: vec![],
            outbound: None,
            limit_exceptions: Vec::new(),
            policy: vec![],
            policy_master: vec![],
            footers: false,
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
            names: vec![],
            outbound: Some(outbound),
            limit_exceptions: Vec::new(),
            policy: vec![
                ("myhostname".to_string(), "mx.example.test".to_string()),
                ("relayhost".to_string(), String::new()),
            ],
            policy_master: vec!["held unix n - n - 0 cleanup".to_string()],
            footers: true,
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
            main.contains("\nsmtpd_milters = local:opendkim/opendkim.sock, inet:localhost:11332\n")
        );
        // A footer comes under what leaves, never under what comes in on port 25, and before the
        // signature.
        assert!(main.contains(
            "\nnon_smtpd_milters = local:xpanel/footers.sock, local:opendkim/opendkim.sock, inet:localhost:11332\n"
        ));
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
        let leaving = "  -o smtpd_milters=local:xpanel/footers.sock,local:opendkim/opendkim.sock,inet:localhost:11332\n";
        assert_eq!(master.matches(leaving).count(), 2);
        assert!(!master.contains("127.0.0.1:587"));
        assert!(master.ends_with("\nheld unix n - n - 0 cleanup"));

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
        let stripped = strip_system_aliases(&format!("{}ops: bob\n", file.content)).unwrap();
        assert_eq!(stripped.content, "postmaster: root\nops: bob\n");
        assert_eq!(strip_system_aliases(&stripped.content), None);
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
