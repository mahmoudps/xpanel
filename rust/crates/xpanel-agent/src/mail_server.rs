//! Observed Postfix and Dovecot settings beside what xPanel renders for them. Reads use fixed
//! argv only (`postconf -n`, `postconf -M`, `doveconf -h <setting>`), never options that can
//! print secrets; the rendered side is the managed blocks of the current desired generation.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};

use crate::error::xpanel_err;
use crate::executor::LinuxHostExecutor;
use crate::ports::now_iso_millis_utc;
use crate::reconciler::RenderedConfigFile;

const POSTCONF: &str = "/usr/sbin/postconf";
const DOVECONF: &str = "/usr/bin/doveconf";
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
const MAX_VALUE: usize = 4096;
const MAX_DOVECOT_VALUE: usize = 1024;
const MAX_SERVICES: usize = 64;

/// doveconf(1) -h prints only the named value; none of these holds a secret, and the certificate
/// and key settings (2.3 names, then the 2.4 renames) keep only a file reference.
pub const DOVECOT_SETTINGS: [&str; 12] = [
    "protocols",
    "listen",
    "ssl",
    "ssl_min_protocol",
    "ssl_cipher_list",
    "ssl_prefer_server_ciphers",
    "ssl_server_prefer_ciphers",
    "ssl_cert",
    "ssl_key",
    "ssl_server_cert_file",
    "ssl_server_key_file",
    "auth_mechanisms",
];
const DOVECOT_PATHS: [&str; 4] = [
    "ssl_cert",
    "ssl_key",
    "ssl_server_cert_file",
    "ssl_server_key_file",
];

/// main.cf parameters per page. Password maps, credentials and table contents are never listed.
pub fn page_keys(page: &str) -> Option<&'static [&'static str]> {
    Some(match page {
        "server" => &[
            "myhostname",
            "mydomain",
            "myorigin",
            "inet_interfaces",
            "inet_protocols",
            "mynetworks",
            "compatibility_level",
            "smtpd_banner",
            "smtpd_tls_security_level",
            "smtpd_tls_auth_only",
            "smtpd_tls_cert_file",
            "smtpd_tls_protocols",
            "smtpd_tls_mandatory_protocols",
            "smtpd_tls_ciphers",
            "smtpd_tls_mandatory_ciphers",
            "smtpd_tls_exclude_ciphers",
            "tls_preempt_cipherlist",
            "smtp_tls_security_level",
            "smtp_tls_protocols",
            "smtp_tls_mandatory_protocols",
            "smtp_tls_ciphers",
            "smtpd_sasl_auth_enable",
            "smtpd_sasl_type",
            "smtpd_sasl_path",
            "smtpd_sender_login_maps",
            "smtpd_relay_restrictions",
            "smtpd_recipient_restrictions",
            "smtpd_sender_restrictions",
            "smtpd_client_restrictions",
            "smtpd_helo_required",
            "smtpd_milters",
            "non_smtpd_milters",
            "milter_protocol",
            "milter_default_action",
            "recipient_delimiter",
            "mailbox_size_limit",
        ],
        "routing" => &[
            "relayhost",
            "mydestination",
            "relay_domains",
            "virtual_mailbox_domains",
            "virtual_mailbox_maps",
            "virtual_alias_domains",
            "virtual_alias_maps",
            "virtual_transport",
            "transport_maps",
            "default_transport",
            "relay_transport",
            "local_transport",
            "alias_maps",
            "sender_dependent_relayhost_maps",
            "sender_dependent_default_transport_maps",
        ],
        "outbound" => &[
            "message_size_limit",
            "smtpd_recipient_limit",
            "smtpd_client_message_rate_limit",
            "smtpd_client_recipient_rate_limit",
            "smtpd_client_connection_rate_limit",
            "smtpd_client_connection_count_limit",
            "smtpd_client_event_limit_exceptions",
            "anvil_rate_time_unit",
            "default_destination_concurrency_limit",
            "default_destination_recipient_limit",
            "default_destination_rate_delay",
            "smtp_destination_concurrency_limit",
            "default_process_limit",
        ],
        _ => return None,
    })
}

/// master.cf `-o` overrides shown for inet services; any other override is listed by name only.
const MASTER_OPTIONS: [&str; 15] = [
    "syslog_name",
    "smtpd_tls_security_level",
    "smtpd_tls_wrappermode",
    "smtpd_tls_auth_only",
    "smtpd_sasl_auth_enable",
    "smtpd_sasl_type",
    "smtpd_sasl_path",
    "smtpd_sender_login_maps",
    "smtpd_sender_restrictions",
    "smtpd_relay_restrictions",
    "smtpd_client_restrictions",
    "smtpd_tls_cert_file",
    "smtpd_recipient_restrictions",
    "smtpd_reject_unlisted_recipient",
    "milter_macro_daemon_name",
];

fn control(v: &str) -> bool {
    v.chars().any(|c| {
        c.is_control()
            || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
    })
}

fn name_ok(v: &str) -> bool {
    (1..=128).contains(&v.len())
        && v.bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// postconf(5)/master(5): a line that starts with whitespace continues the previous one.
fn logical_lines(text: &str) -> Option<Vec<String>> {
    let mut lines: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        if raw.trim().is_empty() {
            continue;
        }
        if raw.starts_with([' ', '\t']) {
            let last = lines.last_mut()?;
            last.push(' ');
            last.push_str(raw.trim());
        } else {
            lines.push(raw.trim_end().to_owned());
        }
    }
    (!lines.iter().any(|l| control(l))).then_some(lines)
}

/// `name = value` lines (postconf -n output, or a rendered main.cf block); a repeated name is
/// malformed.
pub fn parse_main(text: &str) -> Option<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for line in logical_lines(text)? {
        let (name, value) = line.split_once(" =")?;
        if !name_ok(name) || !(value.is_empty() || value.starts_with(' ')) {
            return None;
        }
        if out
            .insert(name.to_owned(), value.trim().to_owned())
            .is_some()
        {
            return None;
        }
    }
    Some(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MasterService {
    pub service: String,
    pub fields: String,
    pub options: BTreeMap<String, String>,
    pub other: Vec<String>,
}

fn flag(v: &str) -> bool {
    matches!(v, "y" | "n" | "-")
}

fn digits(v: &str, max: usize) -> bool {
    (1..=max).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_digit())
}

/// postconf -M: `service type private unpriv chroot wakeup maxproc command [args]`, inet only.
pub fn parse_master(text: &str) -> Option<Vec<MasterService>> {
    let mut out: Vec<MasterService> = Vec::new();
    let mut seen = Vec::new();
    for line in logical_lines(text)? {
        let parts: Vec<&str> = line.split_whitespace().collect();
        let [
            service,
            kind,
            private,
            unpriv,
            chroot,
            wakeup,
            maxproc,
            command,
            args @ ..,
        ] = parts.as_slice()
        else {
            return None;
        };
        let service_ok = (1..=128).contains(&service.len())
            && service
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.:[]/-".contains(&b));
        let ok = service_ok
            && ["inet", "unix", "unix-dgram", "fifo", "pass"].contains(kind)
            && [private, unpriv, chroot].iter().all(|f| flag(f))
            && (*wakeup == "-" || digits(wakeup.trim_end_matches('?'), 9))
            && (*maxproc == "-" || digits(maxproc, 9))
            && (1..=128).contains(&command.len())
            && command
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_./-".contains(&b));
        let key = format!("{service} {kind}");
        if !ok || seen.contains(&key) {
            return None;
        }
        seen.push(key);
        if *kind != "inet" {
            continue;
        }
        let mut options = BTreeMap::new();
        let mut other = Vec::new();
        let mut i = 0;
        while i < args.len() {
            if args[i] != "-o" {
                i += 1;
                continue;
            }
            i += 1;
            let mut spec = args.get(i)?.to_string();
            // master(5), Postfix >= 3.0: `-o { name = value }` may hold whitespace.
            if spec.starts_with('{') {
                while !spec.ends_with('}') {
                    i += 1;
                    spec.push(' ');
                    spec.push_str(args.get(i)?);
                }
                spec = spec[1..spec.len() - 1].trim().to_owned();
            }
            i += 1;
            let (name, value) = spec.split_once('=')?;
            let (name, value) = (name.trim(), value.trim());
            if !name_ok(name) {
                return None;
            }
            if MASTER_OPTIONS.contains(&name) {
                if value.len() > MAX_VALUE {
                    return None;
                }
                options.insert(name.to_owned(), value.to_owned());
            } else if !other.iter().any(|o| o == name) {
                other.push(name.to_owned());
            }
        }
        out.push(MasterService {
            service: service.to_string(),
            fields: [*kind, private, unpriv, chroot, wakeup, maxproc, command].join(" "),
            options,
            other,
        });
    }
    (out.len() <= MAX_SERVICES).then_some(out)
}

fn managed_block(text: &str) -> &str {
    let begin = xpanel_os::mail::MANAGED_BLOCK_BEGIN;
    let Some(start) = text.find(begin) else {
        return "";
    };
    let rest = &text[start + begin.len()..];
    rest.find(xpanel_os::mail::MANAGED_BLOCK_END)
        .map_or("", |end| &rest[..end])
}

fn is_file_reference(v: &str) -> bool {
    let p = v.strip_prefix('<').unwrap_or(v);
    p.starts_with('/')
        && p.len() <= 4096
        && !p.contains("/../")
        && p.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._/-".contains(&b))
}

/// One host read; every value is observed output, never a default.
pub struct Observation {
    pub observed_at: String,
    pub postfix: Option<BTreeMap<String, String>>,
    pub master: Option<Vec<MasterService>>,
    pub dovecot: BTreeMap<&'static str, Option<String>>,
}

async fn stdout(executor: &LinuxHostExecutor, argv: &[&str]) -> Option<String> {
    let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
    let r = executor.run_command(&argv).await.ok()?;
    (r.ok && r.stdout.len() <= MAX_OUTPUT_BYTES).then_some(r.stdout)
}

pub async fn observe(executor: &LinuxHostExecutor) -> Observation {
    let postfix = stdout(executor, &[POSTCONF, "-n"])
        .await
        .and_then(|t| parse_main(&t));
    let master = stdout(executor, &[POSTCONF, "-M"])
        .await
        .and_then(|t| parse_master(&t));
    let mut dovecot = BTreeMap::new();
    for name in DOVECOT_SETTINGS {
        // A setting this Dovecot does not know (each version names its TLS settings its own way) exits non-zero and stays unread.
        let value = stdout(executor, &[DOVECONF, "-h", name])
            .await
            .map(|v| v.strip_suffix('\n').unwrap_or(&v).to_owned())
            .filter(|v| {
                v.len() <= MAX_DOVECOT_VALUE
                    && !control(v)
                    && (!DOVECOT_PATHS.contains(&name) || v.is_empty() || is_file_reference(v))
            });
        dovecot.insert(name, value);
    }
    Observation {
        observed_at: now_iso_millis_utc(),
        postfix,
        master,
        dovecot,
    }
}

/// What the current desired generation renders: the managed main.cf and master.cf blocks, and
/// the `name = value` lines of the Dovecot files xPanel writes.
pub struct Desired {
    pub main: BTreeMap<String, String>,
    pub master: Vec<MasterService>,
    pub dovecot: BTreeMap<String, String>,
}

pub fn desired(
    files: &[RenderedConfigFile],
    postfix_dir: &str,
    dovecot_dir: &str,
) -> Option<Desired> {
    let file = |path: String| {
        files
            .iter()
            .find(|f| f.path == path)
            .map(|f| f.content.as_str())
    };
    let main = parse_main(managed_block(
        file(format!("{postfix_dir}/main.cf")).unwrap_or(""),
    ))?;
    let master = parse_master(managed_block(
        file(format!("{postfix_dir}/master.cf")).unwrap_or(""),
    ))?;
    let mut dovecot = BTreeMap::new();
    let prefix = format!("{dovecot_dir}/conf.d/");
    for f in files.iter().filter(|f| f.path.starts_with(&prefix)) {
        // Top-level `name = value` lines only; sections and comments are not settings.
        let mut depth = 0usize;
        for line in f.content.lines().map(str::trim) {
            if line.ends_with('{') {
                depth += 1;
            } else if line == "}" {
                depth = depth.saturating_sub(1);
            } else if depth == 0
                && !line.starts_with('#')
                && let Some((k, v)) = line.split_once(" = ")
                && DOVECOT_SETTINGS.contains(&k)
            {
                dovecot.insert(k.to_owned(), v.trim().to_owned());
            }
        }
    }
    Some(Desired {
        main,
        master,
        dovecot,
    })
}

/// postconf(5): list values split on commas and whitespace, so separators alone are not drift.
fn same(a: &str, b: &str) -> bool {
    fn words(v: &str) -> impl Iterator<Item = &str> {
        v.split([' ', '\t', ',', '\n']).filter(|w| !w.is_empty())
    }
    words(a).eq(words(b))
}

fn compare(
    rendered: bool,
    read: bool,
    observed: Option<&str>,
    desired: Option<&str>,
) -> &'static str {
    match (rendered, desired, read, observed) {
        (false, ..) => "unknown",
        (_, None, ..) => "not-managed",
        (_, _, false, _) => "unknown",
        (_, Some(d), _, Some(o)) if same(o, d) => "match",
        _ => "drift",
    }
}

fn submission(service: &str) -> bool {
    let tail = service.rsplit(':').next().unwrap_or(service);
    ["587", "465", "submission", "submissions", "smtps"].contains(&tail)
}

/// The page view: `settings` for the page's main.cf keys (and Dovecot on the server page), and
/// the inet services of master.cf (submission ports only on the outbound page).
pub fn view(page: &str, o: &Observation, d: Option<&Desired>) -> Result<Value> {
    let keys = page_keys(page)
        .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "unknown mail server page"))?;
    let rendered = d.is_some();
    let postfix_read = o.postfix.is_some();
    let mut settings: Vec<Value> = keys
        .iter()
        .map(|k| {
            let observed = o
                .postfix
                .as_ref()
                .and_then(|p| p.get(*k))
                .map(String::as_str);
            let want = d.and_then(|d| d.main.get(*k)).map(String::as_str);
            json!({ "source": "postfix", "key": k, "observed": observed, "desired": want,
                "state": compare(rendered, postfix_read, observed, want) })
        })
        .collect();
    let dovecot_read = o.dovecot.values().any(Option::is_some);
    if page == "server" {
        for k in DOVECOT_SETTINGS {
            let observed = o.dovecot.get(k).cloned().flatten();
            let want = d.and_then(|d| d.dovecot.get(k)).map(String::as_str);
            settings.push(
                json!({ "source": "dovecot", "key": k, "observed": observed, "desired": want,
                "state": compare(rendered, dovecot_read, observed.as_deref(), want) }),
            );
        }
    }
    let master_read = o.master.is_some();
    let mut services = Vec::new();
    if page != "routing" {
        let observed: Vec<&MasterService> = o
            .master
            .iter()
            .flatten()
            .filter(|s| page == "server" || submission(&s.service))
            .collect();
        let mut names: Vec<&str> = d
            .map(|d| d.master.iter().map(|s| s.service.as_str()).collect())
            .unwrap_or_default();
        for s in &observed {
            if !names.contains(&s.service.as_str()) {
                names.push(&s.service);
            }
        }
        for name in names {
            let have = observed.iter().find(|s| s.service == name);
            let want = d.and_then(|d| d.master.iter().find(|s| s.service == name));
            let fields = compare(
                rendered,
                master_read,
                have.map(|s| s.fields.as_str()),
                want.map(|s| s.fields.as_str()),
            );
            let option_states: Vec<&str> = want
                .map(|w| {
                    w.options
                        .iter()
                        .map(|(k, v)| {
                            let seen = have.and_then(|h| h.options.get(k)).map(String::as_str);
                            compare(rendered, master_read, seen, Some(v))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let state = if fields == "drift" || option_states.contains(&"drift") {
                "drift"
            } else if fields == "match" && !option_states.contains(&"unknown") {
                "match"
            } else {
                fields
            };
            services.push(json!({
                "service": name,
                "observed": have.map(|s| &s.fields),
                "desired": want.map(|s| &s.fields),
                "state": state,
                "options": have.map(|s| s.options.clone()).unwrap_or_default(),
                "otherOptions": have.map(|s| s.other.clone()).unwrap_or_default(),
            }));
        }
    }
    let source = |read: bool| if read { "read" } else { "unavailable" };
    Ok(json!({
        "page": page,
        "host": "connected",
        "observedAt": o.observed_at,
        "sources": {
            "postfix": source(postfix_read),
            "master": source(master_read),
            "dovecot": source(dovecot_read),
            "desired": if rendered { "rendered" } else { "unavailable" },
        },
        "settings": settings,
        "services": services,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, content: &str) -> RenderedConfigFile {
        RenderedConfigFile {
            path: path.into(),
            content: content.into(),
            mode: 0o644,
            owner: "root".into(),
            group: "root".into(),
        }
    }

    #[test]
    fn host_output_is_parsed_strictly() {
        let main = parse_main("myhostname = mx.example.com\nsmtpd_milters = inet:127.0.0.1:8891,\n    inet:127.0.0.1:11332\nrelayhost =\n").unwrap();
        assert_eq!(
            main["smtpd_milters"],
            "inet:127.0.0.1:8891, inet:127.0.0.1:11332"
        );
        assert_eq!(main["relayhost"], "");
        assert!(parse_main("a = 1\na = 2\n").is_none());
        assert!(parse_main("not a setting\n").is_none());
        let master = parse_master(
            "smtp inet n - y - - smtpd\nsubmission inet n - n - - smtpd -o syslog_name=postfix/submission -o { smtpd_client_restrictions = permit_sasl_authenticated, reject } -o smtpd_sasl_password=x\npickup unix n - y 60 1 pickup\n",
        )
        .unwrap();
        assert_eq!(master.len(), 2);
        assert_eq!(
            master[1].options["smtpd_client_restrictions"],
            "permit_sasl_authenticated, reject"
        );
        assert_eq!(master[1].other, ["smtpd_sasl_password"]);
        assert!(parse_master("smtp inet n - y - - smtpd\nsmtp inet n - y - - smtpd\n").is_none());
    }

    #[test]
    fn view_compares_the_host_with_the_rendered_generation() {
        let files = [
            file(
                "/etc/postfix/main.cf",
                "myhostname = old\n# xpanel-managed-begin\nmyhostname = mx.example.com\nsmtpd_milters = inet:127.0.0.1:8891\n# xpanel-managed-end\n",
            ),
            file(
                "/etc/postfix/master.cf",
                "# xpanel-managed-begin\nsubmission inet n - n - - smtpd\n  -o syslog_name=postfix/submission\n# xpanel-managed-end\n",
            ),
            file(
                "/etc/dovecot/conf.d/10-auth.conf",
                "# managed\nauth_mechanisms = plain login\nauth_username_format = %Lu\n",
            ),
        ];
        let d = desired(&files, "/etc/postfix", "/etc/dovecot").unwrap();
        let mut dovecot: BTreeMap<&'static str, Option<String>> =
            DOVECOT_SETTINGS.iter().map(|k| (*k, None)).collect();
        dovecot.insert("auth_mechanisms", Some("plain login".into()));
        let o = Observation {
            observed_at: "2026-12-16T00:00:00.000Z".into(),
            postfix: parse_main(
                "myhostname = mx.example.com\nsmtpd_milters = inet:127.0.0.1:9999\nmydomain = example.com\n",
            ),
            master: parse_master(
                "submission inet n - n - - smtpd -o syslog_name=postfix/submission\nsmtp inet n - y - - smtpd\n",
            ),
            dovecot,
        };
        let v = view("server", &o, Some(&d)).unwrap();
        let state = |k: &str| {
            v["settings"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["key"] == k)
                .unwrap()["state"]
                .clone()
        };
        assert_eq!(state("myhostname"), "match");
        assert_eq!(state("smtpd_milters"), "drift");
        assert_eq!(state("mydomain"), "not-managed");
        assert_eq!(state("auth_mechanisms"), "match");
        assert_eq!(v["services"][0]["service"], "submission");
        assert_eq!(v["services"][0]["state"], "match");
        assert_eq!(v["services"][1]["state"], "not-managed");
        let outbound = view("outbound", &o, None).unwrap();
        assert_eq!(outbound["sources"]["desired"], "unavailable");
        assert_eq!(outbound["services"].as_array().unwrap().len(), 1);
        assert_eq!(outbound["settings"][0]["state"], "unknown");
        assert!(view("other", &o, None).is_err());
    }
}
