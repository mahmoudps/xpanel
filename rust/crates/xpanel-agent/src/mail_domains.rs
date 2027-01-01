//! The host's part of what an account settles for its mail domains (`mail/domains.json`): the
//! records a zone here gets, the names that serve a policy for incoming mail, and the look from
//! outside that says whether the policy may be enforced.

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use xpanel_core::validation::is_public;
use xpanel_core::{AccountStatus, Result};
use xpanel_os::mail::MailTls;
use xpanel_os::mail_domains::{
    self as set, MailDomain, MailDomains, dmarc_record, policy_host, policy_record,
    tls_report_record,
};
use xpanel_os::mta_sts::{Mode, PATH, Policy, record_id};
use xpanel_os::{ZoneRecord, ZoneRecordType};
use xpanel_state::paths::{AccountSetting, account_setting};

use crate::executor::{CommandResult, LinuxHostExecutor};
use crate::host_call::{invalid, refused};
use crate::mail_quality::{Answer, Lookups};
use crate::mta_sts::now_seconds;
use crate::ports::{AccountRecord, StateSnapshot, now_iso_millis_utc};
use crate::public_fetch::{self, Fetched};
use crate::routes::AgentAppState;
use crate::state_store::{atomic_write_json, read_json_if_exists};

/// The last look at each policy that is enforced.
const LOOKS: &str = "/var/lib/xpanel/svc/mail-domains.json";
/// A person waits for the answer.
const PATIENCE: Duration = Duration::from_secs(25);
const PROBE_MS: u64 = 12_000;
/// The mail servers of one domain that are asked.
const SERVERS: usize = 6;
/// The domains one night looks at.
const DOMAINS: usize = 500;

static WRITING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// One domain with the settings its account saved for it.
pub(crate) struct Settled {
    pub account_id: String,
    pub username: String,
    pub set: MailDomain,
    /// What is published now, over the mail servers its zone names.
    pub policy: Option<Policy>,
}

/// Every domain with such settings, of the accounts that are active. A file that does not hold is
/// left out: it must not keep the mail of all others from being set up.
pub(crate) fn settled(
    state_root: Option<&Path>,
    snapshot: &StateSnapshot,
) -> BTreeMap<String, Settled> {
    let mut out = BTreeMap::new();
    let Some(root) = state_root else {
        return out;
    };
    let now = now_seconds().max(0) as u64;
    let active = |a: &&AccountRecord| a.account.status == AccountStatus::Active;
    for acc in snapshot.accounts.iter().filter(active) {
        let username = &acc.account.username;
        let path = root.join(account_setting(username, AccountSetting::MailDomains));
        let saved: MailDomains = match read_json_if_exists(&path) {
            Ok(saved) => saved.unwrap_or_default(),
            Err(e) => {
                tracing::warn!(account = %username, error = %e.message, "the settings of the mail domains were not read");
                continue;
            }
        };
        for (domain, set) in saved.domains {
            let owned = |d: &crate::ports::DomainRecord| {
                d.account_id == acc.account.id && d.name.eq_ignore_ascii_case(&domain)
            };
            if set.check().is_err() || !snapshot.domains.iter().any(owned) {
                continue;
            }
            let policy = set.policy(zone_mx(snapshot, &domain), now);
            let settled = Settled {
                account_id: acc.account.id.clone(),
                username: username.clone(),
                set,
                policy,
            };
            out.insert(domain, settled);
        }
    }
    out
}

/// The mail servers the zone of a domain names, the first choice first; none when the zone is not
/// here.
fn zone_mx(snapshot: &StateSnapshot, domain: &str) -> Vec<String> {
    let zones = snapshot.zones.iter().filter_map(|z| {
        let zone = z.name.trim_end_matches('.').to_ascii_lowercase();
        owner_in(domain, &zone).map(|_| (zone, z))
    });
    let Some((zone, found)) = zones.max_by_key(|(zone, _)| zone.len()) else {
        return Vec::new();
    };
    let mx = found.records.iter();
    let mx = mx.filter(|r| r.record_type.eq_ignore_ascii_case("MX"));
    let mx = mx.map(|r| (r.name.as_str(), r.content.as_str(), r.priority));
    set::mail_servers(domain, &zone, mx)
}

/// The label of `name` in `zone`, `@` for the zone itself.
fn owner_in(name: &str, zone: &str) -> Option<String> {
    if name == zone {
        return Some("@".to_owned());
    }
    name.strip_suffix(&format!(".{zone}")).map(str::to_owned)
}

/// What the zone of a domain says about its mail.
pub(crate) struct ZoneWords {
    pub domain: String,
    /// The policy, once its name is served.
    pub policy: Option<Policy>,
    pub reports: bool,
}

/// Adds the words of the domains that lie in `zone` to its records.
pub(crate) fn add_to_zone(zone: &str, records: &mut Vec<ZoneRecord>, words: &[ZoneWords]) {
    for w in words {
        let Some(owner) = owner_in(&w.domain, zone) else {
            continue;
        };
        let at = |label: &str| match owner.as_str() {
            "@" => label.to_owned(),
            sub => format!("{label}.{sub}"),
        };
        if let Some(policy) = &w.policy {
            put_text(zone, records, at("_mta-sts"), "v=stsv1", |_| {
                policy_record(policy)
            });
        }
        if w.reports {
            put_text(zone, records, at("_smtp._tls"), "v=tlsrptv1", |old| {
                tls_report_record(old, &w.domain)
            });
            put_text(zone, records, at("_dmarc"), "v=dmarc1", |old| {
                dmarc_record(old, &w.domain)
            });
        }
    }
}

/// Changes the text record of `owner` that begins with `kind`, or adds it. A name that is an alias
/// of another one holds no records of its own and stays so.
fn put_text(
    zone: &str,
    records: &mut Vec<ZoneRecord>,
    owner: String,
    kind: &str,
    text: impl Fn(Option<&str>) -> String,
) {
    let mut here = records
        .iter()
        .filter(|r| r.name.eq_ignore_ascii_case(&owner));
    if here.any(|r| r.record_type == ZoneRecordType::Cname) {
        return;
    }
    let old = records.iter_mut().find(|r| {
        r.record_type == ZoneRecordType::Txt
            && r.name.eq_ignore_ascii_case(&owner)
            && r.content
                .trim_matches('"')
                .to_ascii_lowercase()
                .starts_with(kind)
    });
    match old {
        Some(record) => record.content = text(Some(record.content.trim_matches('"'))),
        None => records.push(ZoneRecord {
            zone: zone.to_owned(),
            name: owner,
            record_type: ZoneRecordType::Txt,
            ttl: 3600,
            content: text(None),
            priority: None,
        }),
    }
}

/// The names of an account's domains that serve a policy, each with the certificate that covers it.
pub(crate) fn served(
    settled: &BTreeMap<String, Settled>,
    account_id: &str,
    certificate: impl Fn(&str) -> Option<MailTls>,
    free: impl Fn(&str) -> bool,
) -> Vec<(String, MailTls, Policy)> {
    let own = settled.iter().filter(|(_, s)| s.account_id == account_id);
    own.filter_map(|(domain, s)| {
        let name = policy_host(domain);
        let policy = s.policy.clone().filter(|_| free(&name))?;
        Some((name.clone(), certificate(&name)?, policy))
    })
    .collect()
}

// ---- The look from outside ------------------------------------------------------------------------

/// What a mail server said to an encrypted greeting.
fn greeting(said: &CommandResult) -> &'static str {
    let text = format!("{}{}", said.stdout, said.stderr);
    if said.ok && text.contains("Verify return code: 0 (ok)") {
        "trusted"
    } else if text.contains("BEGIN CERTIFICATE") || text.contains("verify error") {
        "untrusted"
    } else if text.contains("starttls") || text.contains("STARTTLS") {
        "no_tls"
    } else {
        "unreachable"
    }
}

async fn server_says(name: &str) -> Result<&'static str> {
    let found = tokio::net::lookup_host((name, 25)).await;
    let mut found = found.into_iter().flatten().map(|a| a.ip());
    let Some(ip) = found.find(|ip: &IpAddr| is_public(*ip)) else {
        return Ok("unreachable");
    };
    let connect = SocketAddr::new(ip, 25).to_string();
    let argv = [
        "/usr/bin/openssl",
        "s_client",
        "-starttls",
        "smtp",
        "-connect",
        &connect,
        "-servername",
        name,
        "-verify_hostname",
        name,
        "-verify_return_error",
    ];
    let run = LinuxHostExecutor::with_limits(PROBE_MS, 256 * 1024);
    let said = run
        .run_command_input(&argv.map(str::to_owned), None, Some(b"QUIT\r\n"))
        .await;
    Ok(said.map_or("unreachable", |said| greeting(&said)))
}

/// What a sending server finds: the record, the policy file, and at each mail server a certificate
/// for its name. `ok` only when all of it holds.
async fn look(executor: &LinuxHostExecutor, domain: &str, policy: &Policy) -> Result<Value> {
    let mut dns = Lookups::new(executor, PATIENCE);
    let record = match dns.txt(&format!("_mta-sts.{domain}")).await {
        Answer::Records(records) => match record_id(&records) {
            Some(_) if records.contains(&policy_record(policy)) => "ok",
            Some(_) => "older",
            None => "missing",
        },
        _ => "unknown",
    };
    let address = format!("https://{}{PATH}", policy_host(domain));
    let address = url::Url::parse(&address).map_err(|_| invalid("domain", "unknown domain"))?;
    let file = match public_fetch::get(&address, xpanel_os::mta_sts::MAX_BYTES, 15).await? {
        Fetched::Body(body) => {
            let read = std::str::from_utf8(&body).ok().and_then(Policy::parse);
            if read.as_ref() == Some(policy) {
                "ok"
            } else {
                "differs"
            }
        }
        Fetched::NotPublic => "no_address",
        Fetched::Status(_) => "missing",
        Fetched::Failed => "unreachable",
    };
    let live = match dns.dig("MX", domain).await {
        Answer::Records(lines) => lines,
        _ => Vec::new(),
    };
    let names = live.iter().filter_map(|line| {
        let name = line.split_whitespace().last()?;
        set::mx_name(name, domain)
    });
    let names: Vec<String> = names.take(SERVERS).collect();
    let asked = names.iter().map(|name| async move {
        let named = policy.names(name);
        Ok::<_, xpanel_core::XpanelError>(json!({
            "name": name, "named": named, "greeting": server_says(name).await?,
        }))
    });
    let servers = futures::future::try_join_all(asked).await?;
    let sound = |s: &Value| s["named"] == true && s["greeting"] == "trusted";
    let ok = record == "ok" && file == "ok" && !servers.is_empty() && servers.iter().all(sound);
    Ok(json!({
        "ok": ok, "record": record, "file": file, "servers": servers,
        "checkedAt": now_iso_millis_utc(),
    }))
}

fn looks() -> BTreeMap<String, Value> {
    read_json_if_exists(Path::new(LOOKS))
        .ok()
        .flatten()
        .unwrap_or_default()
}

async fn note(domain: &str, said: Value) -> Result<()> {
    let _held = WRITING.lock().await;
    let mut all = looks();
    all.insert(domain.to_owned(), said);
    atomic_write_json(Path::new(LOOKS), &all, 0o600)
}

fn all_settled(state: &AgentAppState) -> Result<BTreeMap<String, Settled>> {
    let snapshot = state.store.read_snapshot()?;
    Ok(settled(Some(state.store.root_dir()), &snapshot))
}

/// `status` and `check` of the domains of one account.
pub(crate) async fn handle(
    state: &AgentAppState,
    acc: &AccountRecord,
    op: &str,
    body: &Value,
) -> Result<Value> {
    let mut own = all_settled(state)?;
    own.retain(|_, s| s.account_id == acc.account.id);
    match op {
        "status" => {
            let mut looks = looks();
            looks.retain(|domain, _| own.contains_key(domain));
            let snapshot = state.store.read_snapshot()?;
            let certificates: BTreeMap<&String, bool> = (own.iter())
                .filter(|(_, s)| s.policy.is_some())
                .map(|(domain, _)| {
                    let name = policy_host(domain);
                    let covering = crate::mail_certificate::covering(&snapshot, &name);
                    (domain, covering.is_some())
                })
                .collect();
            Ok(json!({ "checks": looks, "certificates": certificates }))
        }
        "check" => {
            let domain = body["domain"].as_str().unwrap_or_default();
            let policy = own.get(domain).and_then(|s| s.policy.as_ref());
            let Some(policy) = policy.filter(|p| p.mode != Mode::None) else {
                return Err(refused(
                    xpanel_core::ErrorCode::PreconditionFailed,
                    "no_policy",
                    "the domain publishes no policy for incoming mail",
                ));
            };
            let said = look(&state.executor, domain, policy).await?;
            note(domain, said.clone()).await?;
            Ok(said)
        }
        _ => crate::mail_reports::handle(state, acc, op, body).await,
    }
}

/// Looks again at each policy that is enforced: with a broken one other servers hold the mail back.
pub(crate) async fn nightly(state: &AgentAppState) -> Result<()> {
    let all = all_settled(state)?;
    let enforced = all.iter().filter_map(|(domain, s)| {
        let policy = s.policy.as_ref()?;
        (policy.mode == Mode::Enforce).then_some((domain, policy))
    });
    let mut seen = BTreeMap::new();
    for (domain, policy) in enforced.take(DOMAINS) {
        seen.insert(domain.clone(), look(&state.executor, domain, policy).await?);
    }
    let _held = WRITING.lock().await;
    let mut kept = looks();
    kept.retain(|domain, _| all.contains_key(domain));
    kept.extend(seen);
    if !kept.is_empty() || Path::new(LOOKS).exists() {
        atomic_write_json(Path::new(LOOKS), &kept, 0o600)?;
    }
    Ok(())
}

/// The enforced policies that did not hold at the last look.
pub(crate) fn broken() -> Vec<String> {
    let failed = looks().into_iter().filter(|(_, said)| said["ok"] == false);
    failed.map(|(domain, _)| domain).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> StateSnapshot {
        serde_json::from_value(json!({
            "revision": 1,
            "zones": [{ "id": "z1", "name": "a.test", "serial": 1, "records": [
                { "name": "@", "type": "MX", "content": "backup.other.test.", "priority": 20, "ttl": 300 },
                { "name": "@", "type": "MX", "content": "mail.a.test.", "priority": 10, "ttl": 300 },
                { "name": "shop", "type": "MX", "content": "mail", "priority": 10, "ttl": 300 }
            ]}]
        }))
        .unwrap()
    }

    fn text<'r>(records: &'r [ZoneRecord], owner: &str) -> Vec<&'r str> {
        let of = records.iter().filter(|r| r.name == owner);
        of.map(|r| r.content.as_str()).collect()
    }

    fn record(name: &str, record_type: ZoneRecordType, content: &str) -> ZoneRecord {
        ZoneRecord {
            zone: "a.test".to_owned(),
            name: name.to_owned(),
            record_type,
            ttl: 300,
            content: content.to_owned(),
            priority: None,
        }
    }

    #[test]
    fn a_policy_names_the_servers_of_the_zone() {
        let snapshot = snapshot();
        assert_eq!(
            zone_mx(&snapshot, "a.test"),
            ["mail.a.test", "backup.other.test"]
        );
        assert_eq!(zone_mx(&snapshot, "shop.a.test"), ["mail.a.test"]);
        assert!(zone_mx(&snapshot, "b.test").is_empty());
    }

    #[test]
    fn a_zone_says_who_reads_the_reports_beside_what_it_said() {
        let mut records = vec![
            record(
                "_dmarc",
                ZoneRecordType::Txt,
                "v=DMARC1; p=reject; rua=mailto:me@a.test",
            ),
            record("_mta-sts", ZoneRecordType::Txt, "v=STSv1; id=1"),
            record("_dmarc.shop", ZoneRecordType::Cname, "dmarc.other.test."),
        ];
        let policy = Policy {
            mode: Mode::Testing,
            mx: vec!["mail.a.test".to_owned()],
            max_age: 86_400,
        };
        let words = |domain: &str| ZoneWords {
            domain: domain.to_owned(),
            policy: Some(policy.clone()),
            reports: true,
        };
        add_to_zone(
            "a.test",
            &mut records,
            &[words("a.test"), words("shop.a.test"), words("b.test")],
        );
        assert_eq!(
            text(&records, "_dmarc"),
            ["v=DMARC1; p=reject; rua=mailto:me@a.test,mailto:mail-reports@a.test"]
        );
        assert_eq!(text(&records, "_mta-sts"), [policy_record(&policy)]);
        assert_eq!(text(&records, "_dmarc.shop"), ["dmarc.other.test."]);
        assert_eq!(
            text(&records, "_smtp._tls.shop"),
            ["v=TLSRPTv1; rua=mailto:mail-reports@shop.a.test"]
        );
        assert_eq!(records.len(), 6);
    }

    #[test]
    fn a_greeting_is_read_from_what_openssl_prints() {
        let said = |ok, stdout: &str, stderr: &str| {
            greeting(&CommandResult {
                ok,
                code: i32::from(!ok),
                stdout: stdout.to_owned(),
                stderr: stderr.to_owned(),
            })
        };
        assert_eq!(said(true, "Verify return code: 0 (ok)", ""), "trusted");
        let wrong = "verify error:num=62:hostname mismatch";
        assert_eq!(said(false, "", wrong), "untrusted");
        let bare = "Didn't find STARTTLS in server response, trying anyway...";
        assert_eq!(said(false, "", bare), "no_tls");
        assert_eq!(said(false, "", "connect:errno=111"), "unreachable");
    }
}
