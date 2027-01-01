//! The certificates mail programs get: one for the server's host name and one for each mail name of
//! a customer. The panel's own one, which `xpanel-ctl tls` orders and renews, counts beside the
//! stored ones; Dovecot and Postfix read it where it lies, so no second copy of its key exists. The
//! minute's check here also has a configuration written again whose certificate files are lost: no
//! service starts with it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use serde_json::{Value, json};
use xpanel_core::Result;
use xpanel_os::mail::{
    MailName, MailTls, PanelCertificate, host_name_untrusted, mail_hostname_tls, mail_names,
};
use xpanel_os::time_util::now_epoch_millis;
use xpanel_os::types::{Certificate, Domain, ServiceRole};
use xpanel_os::web::{DEFAULT_TLS_CERT, DEFAULT_TLS_KEY, MailAutoconfig, pair_intact};

use crate::dns_host::HostRun;
use crate::executor::HostAction;
use crate::mail_server::{MasterService, parse_master};
use crate::ports::{StateSnapshot, is_valid_domain_name};
use crate::routes::AgentAppState;
use crate::state_store::FileDesiredStateStore;

pub const INTERVAL_SECS: u64 = 60;

/// The file of the mail configuration that names the pair in use.
const MAILBOX_CONF: &str = "conf.d/11-xpanel-mailboxes.conf";

/// What Dovecot and Postfix serve.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Served {
    /// For the server's host name and for a program that names none of `names`. Without one
    /// Dovecot keeps the distribution's own and submission stays closed to the outside.
    pub own: Option<MailTls>,
    /// Whether mail programs accept `own` at the host name.
    pub own_trusted: bool,
    /// For the names of customers, each once and in order.
    pub names: Vec<MailName>,
}

impl Served {
    /// The mail name of a domain itself, where a certificate covers it.
    fn own_name(&self, domain: &str) -> Option<String> {
        let own = mail_name(domain);
        self.names.iter().any(|n| n.name == own).then_some(own)
    }
}

pub(crate) fn served(snapshot: &StateSnapshot, hostname: &str) -> Served {
    choose(
        snapshot,
        hostname,
        panel_certificate().as_ref(),
        now_epoch_millis(),
        crate::autossl::pair_on_disk,
    )
}

/// The certificate a browser accepts at `name`: a stored one, or the panel's own.
pub(crate) fn covering(snapshot: &StateSnapshot, name: &str) -> Option<MailTls> {
    let mut certs = crate::compiler::to_os_certificates(&snapshot.certificates);
    certs.retain(|c| crate::autossl::pair_on_disk(&c.id));
    covering_in(&certs, name)
}

/// [`covering`] among `certs`, whose files are there.
pub(crate) fn covering_in(certs: &[Certificate], name: &str) -> Option<MailTls> {
    mail_hostname_tls(
        name,
        certs,
        panel_certificate().as_ref(),
        now_epoch_millis(),
    )
}

/// `whole` tells by the id of a stored certificate whether its files can be read: one lost file
/// keeps both services from starting.
fn choose(
    snapshot: &StateSnapshot,
    hostname: &str,
    panel: Option<&PanelCertificate>,
    now_ms: i64,
    whole: impl Fn(&str) -> bool,
) -> Served {
    let mut certs = crate::compiler::to_os_certificates(&snapshot.certificates);
    certs.retain(|c| whole(&c.id));
    let holders = snapshot.domains.iter();
    let holders: BTreeMap<&str, &str> = holders
        .map(|d| (d.name.as_str(), d.account_id.as_str()))
        .collect();
    let mut names = BTreeMap::new();
    for (domain, (account, _)) in crate::compiler::domains_with_mail(snapshot) {
        let account = account.account.id.as_str();
        // A certificate answers only for the names of the account that holds it.
        let certs = certs.iter();
        let certs: Vec<Certificate> = certs
            .filter(|c| {
                c.account_id
                    .as_deref()
                    .is_none_or(|holder| holder == account)
            })
            .cloned()
            .collect();
        for name in mail_names(&domain) {
            let others = holders.get(name.as_str()).is_some_and(|h| *h != account);
            if name == hostname || others || is_valid_domain_name(&name).is_err() {
                continue;
            }
            if let Some(tls) = mail_hostname_tls(&name, &certs, panel, now_ms) {
                names.insert(name, tls);
            }
        }
    }
    let names = names.into_iter();
    let names: Vec<MailName> = names.map(|(name, tls)| MailName { name, tls }).collect();
    let trusted = mail_hostname_tls(hostname, &certs, panel, now_ms);
    let own_trusted = trusted.is_some();
    // With a name of a customer served, the ports are open, and Postfix needs a pair for every
    // other name: the panel's, or the server's self-signed one.
    let own = trusted.or_else(|| {
        (!names.is_empty()).then(|| match panel {
            Some(panel) => panel.files.clone(),
            None => MailTls {
                cert_file: DEFAULT_TLS_CERT.to_owned(),
                key_file: DEFAULT_TLS_KEY.to_owned(),
            },
        })
    });
    Served {
        own,
        own_trusted,
        names,
    }
}

/// The mail name of a domain with mailboxes.
fn mail_name(domain: &str) -> String {
    format!("mail.{}", domain.to_ascii_lowercase())
}

/// The name of [`client_host`] with what is served, and whether mail programs trust that name.
fn client_name(
    store: &FileDesiredStateStore,
    domain: &str,
) -> Result<(Option<String>, bool, Served)> {
    let snapshot = store.read_snapshot()?;
    let hostname = crate::mail_ops::mail_client_hostname(store);
    let served = served(&snapshot, hostname.as_deref().unwrap_or_default());
    if let Some(own) = served.own_name(domain) {
        return Ok((Some(own), true, served));
    }
    Ok((hostname, served.own_trusted, served))
}

/// The name customers give their mail programs for a domain: its own mail name where a certificate
/// covers that one, else the server's host name. None while no host name is saved.
pub(crate) fn client_host(store: &FileDesiredStateStore, domain: &str) -> Result<Option<String>> {
    Ok(client_name(store, domain)?.0)
}

/// The name of [`client_host`], and whether mail programs outside this server can send through it
/// now. `missingName` is the name of the domain that still needs a trusted certificate for that.
pub(crate) async fn client_access<R: HostRun>(
    run: &R,
    store: &FileDesiredStateStore,
    domain: &str,
) -> Result<(Option<String>, Value)> {
    let (host, trusted, served) = client_name(store, domain)?;
    let open = master_services(run).await.map(|s| submission_open(&s));
    let state = sending(open, trusted, &served);
    let missing = (!trusted && state != "open").then(|| mail_name(domain));
    Ok((host, json!({ "state": state, "missingName": missing })))
}

/// `open` tells whether Postfix takes letters from outside, `trusted` whether mail programs accept
/// the certificate of the name they are given.
fn sending(open: Option<bool>, trusted: bool, served: &Served) -> &'static str {
    match open {
        None => "unknown",
        Some(false) => "closed",
        // Open without a name of a customer: a certificate was chosen in the mail server's settings.
        Some(true) if trusted || served.names.is_empty() => "open",
        Some(true) => "untrusted",
    }
}

/// What mail programs are told about the domains of one account whose mail this server keeps
/// (`mail_here`). A domain gets nothing without a name for its mail server that a trusted
/// certificate covers: a program would warn of it or refuse it. `free` tells whether a name can
/// have a server block of its own.
pub(crate) fn autoconfig(
    domains: &[Domain],
    mail_here: impl Fn(&str) -> bool,
    served: &Served,
    hostname: &str,
    certs: &[Certificate],
    free: impl Fn(&str) -> bool,
) -> BTreeMap<String, MailAutoconfig> {
    let now_ms = now_epoch_millis();
    let settings = |d: &Domain| {
        let host = served.own_name(&d.name);
        let hostname = host.or_else(|| served.own_trusted.then(|| hostname.to_owned()))?;
        let named = |label: &str| {
            let name = format!("{label}.{}", d.name);
            let usable = is_valid_domain_name(&name).is_ok() && free(&name);
            let tls = mail_hostname_tls(&name, certs, None, now_ms);
            usable.then_some((name, tls))
        };
        // Outlook asks this one over HTTPS only and warns of a certificate that does not cover it.
        let outlook = named("autodiscover").filter(|(_, tls)| tls.is_some());
        let names = named("autoconfig").into_iter().chain(outlook).collect();
        Some((d.name.clone(), MailAutoconfig { hostname, names }))
    };
    let here = domains.iter().filter(|d| mail_here(&d.name));
    here.filter_map(settings).collect()
}

/// The panel's certificate, when mail programs trust it.
pub(crate) fn panel_certificate() -> Option<PanelCertificate> {
    let endpoint = crate::service_detail::observed_panel_endpoint(None);
    usable(&endpoint)
        .filter(|c| pair_intact(&c.files.cert_file, &c.files.key_file))
        .filter(|c| crate::ssl_store::trusted(&c.files.cert_file, None))
}

/// A panel on an address has no name to give to mail.
fn is_name(host: &str) -> bool {
    host.parse::<std::net::IpAddr>().is_err()
}

/// The pair of an observed panel endpoint, unless a mail program would refuse it.
fn usable(endpoint: &Value) -> Option<PanelCertificate> {
    let refused = |w: &Value| w != "expiring";
    if endpoint["state"] != "observed"
        || endpoint["keyPresent"] != true
        || endpoint["warnings"].as_array()?.iter().any(refused)
    {
        return None;
    }
    let text = |v: &Value| v.as_str().map(str::to_owned);
    let names = endpoint["certificate"]["names"].as_array()?;
    Some(PanelCertificate {
        names: names
            .iter()
            .filter_map(text)
            .filter(|n| is_name(n))
            .collect(),
        not_after: text(&endpoint["certificate"]["notAfter"])?,
        files: MailTls {
            cert_file: text(&endpoint["certPath"])?,
            key_file: text(&endpoint["keyPath"])?,
        },
    })
}

/// The pairs a mailbox configuration names, in the spelling of either Dovecot; the first one is
/// that of the server's host name.
fn named(conf: &str) -> Vec<MailTls> {
    let mut pairs: Vec<MailTls> = Vec::new();
    for (key, value) in conf.lines().filter_map(|line| line.split_once('=')) {
        let file = value.trim().trim_start_matches('<').to_owned();
        match (key.trim(), pairs.last_mut()) {
            ("ssl_cert" | "ssl_server_cert_file", _) => pairs.push(MailTls {
                cert_file: file,
                key_file: String::new(),
            }),
            ("ssl_key" | "ssl_server_key_file", Some(pair)) => pair.key_file = file,
            _ => {}
        }
    }
    pairs
}

/// Whether mail must get other certificates than those it names. Without one for the host name the
/// old ones stay, expired or not: taking them away would close the submission ports.
fn due(named: &[MailTls], wanted: &Served) -> bool {
    let customers = wanted.names.iter().map(|name| &name.tls);
    wanted.own.is_some() && !named.iter().eq(wanted.own.iter().chain(customers))
}

/// What the certificate files on this server tell without a look into the configuration.
#[derive(Debug, PartialEq, Eq)]
struct Seen {
    /// The file of the panel's certificate.
    panel: Option<String>,
    /// The certificates that a service names or the state holds, and whose files are lost.
    lost: BTreeSet<String>,
    /// Whether the panel's ports answer the names of the sites otherwise than they should: the
    /// panel's address, port or name has changed.
    names_due: bool,
    /// Whether phpMyAdmin must get another certificate than the one it names.
    phpmyadmin_due: bool,
}

fn seen(st: &AgentAppState, named: &[MailTls]) -> Result<Seen> {
    let snapshot = st.store.read_snapshot()?;
    let phpmyadmin = crate::phpmyadmin::served_certificate(&crate::host_packages::profile(st)?);
    let stored = crate::autossl::open_store(st).list_certificates(None)?;
    let stored = stored.into_iter().map(|c| c.id);
    let named: BTreeMap<&str, &str> = named
        .iter()
        .map(|pair| (pair.cert_file.as_str(), pair.key_file.as_str()))
        .collect();
    let phpmyadmin_pair = phpmyadmin.iter().map(|p| (&*p.cert_file, &*p.key_file));
    let named = named.into_iter().chain(phpmyadmin_pair);
    let served = named.filter(|(c, k)| !pair_intact(c, k));
    let lost = stored
        .filter(|id| !crate::autossl::pair_on_disk(id))
        .chain(served.map(|(cert, _)| cert.to_owned()))
        .chain(crate::service_detail::panel_certificate_lost())
        .collect();
    let panel = usable(&crate::service_detail::observed_panel_endpoint(None));
    let names = std::fs::read_to_string(xpanel_os::panel_names::SITE_FILE).ok();
    Ok(Seen {
        panel: panel.map(|c| c.files.cert_file),
        lost,
        names_due: crate::panel_binding::site_names(&snapshot) != names,
        phpmyadmin_due: match (&phpmyadmin, &snapshot.server) {
            (Some(now), Some(server)) => {
                let own = &server.settings;
                let (name, _) = crate::compiler::panel_address(&own.hostname, own.panel_port)?;
                *now != crate::phpmyadmin::certificate(&snapshot, &name)
            }
            _ => false,
        },
    })
}

/// Gives mail and phpMyAdmin the panel's certificate after `xpanel-ctl tls` ordered or renewed it, and has the
/// configuration written again when files of a certificate are lost or are back and when the panel
/// has another address. None of it changes anything in the saved state.
pub async fn tick(st: &AgentAppState) -> Result<String> {
    static LAST: Mutex<Option<Seen>> = Mutex::new(None);
    let os = crate::host_packages::profile(st)?;
    let conf = Path::new(&os.paths.dovecot_dir).join(MAILBOX_CONF);
    let named = || std::fs::read_to_string(&conf).map(|conf| named(&conf));
    let mail = named();
    let now = seen(st, mail.as_deref().unwrap_or_default())?;
    let (names_due, phpmyadmin_due) = (now.names_due, now.phpmyadmin_due);
    let (unchanged, files) = {
        let last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
        let lost = last.as_ref().map(|seen| &seen.lost);
        (
            last.as_ref() == Some(&now),
            lost.map_or(!now.lost.is_empty(), |lost| *lost != now.lost),
        )
    };
    if unchanged {
        return Ok("nothing changed".to_owned());
    }
    let mail_due = match &mail {
        Ok(pairs) => due(pairs, &wanted(st)?.1),
        Err(_) => false,
    };
    if files || mail_due || names_due || phpmyadmin_due {
        st.reconciler
            .reconcile_async(false, "system:certificates", Default::default())
            .await?;
    }
    if files && crate::service_detail::panel_certificate_lost().is_some() {
        // The daily renewal orders a new certificate too, up to a day later.
        let order = HostAction::Exec {
            argv: crate::panel_binding::START_REBIND
                .map(str::to_owned)
                .to_vec(),
            run_as_user: None,
        };
        if let Err(e) = st.executor.run_action(&order).await {
            tracing::warn!(error = %e.message, "the panel's certificate is not ordered again yet");
        }
    }
    let now = seen(st, named().as_deref().unwrap_or_default())?;
    *LAST.lock().unwrap_or_else(PoisonError::into_inner) = Some(now);
    Ok(match (files, mail_due) {
        (false, false) if names_due => {
            "the panel's ports were given the names of the sites".to_owned()
        }
        (false, false) if phpmyadmin_due => "phpMyAdmin was given its certificate".to_owned(),
        (true, _) => "the services were given the certificates that are left".to_owned(),
        (_, true) => "mail was given its certificate".to_owned(),
        _ => "mail has its certificate".to_owned(),
    })
}

/// The saved host name and what mail serves by the saved state.
fn wanted(st: &AgentAppState) -> Result<(String, Served)> {
    let snapshot = st.store.read_snapshot()?;
    let hostname = snapshot
        .server
        .as_ref()
        .map(|s| s.settings.hostname.clone());
    let hostname = hostname.unwrap_or_else(|| "localhost".to_owned());
    let served = served(&snapshot, &hostname);
    Ok((hostname, served))
}

/// Whether Postfix takes letters of mail programs outside this server.
fn submission_open(services: &[MasterService]) -> bool {
    services.iter().any(|s| {
        let (address, port) = s.service.rsplit_once(':').unwrap_or(("", &s.service));
        matches!(port, "submission" | "587" | "submissions" | "smtps" | "465")
            && !matches!(address, "127.0.0.1" | "[::1]" | "localhost")
    })
}

/// The services Postfix runs, None where they cannot be read.
async fn master_services<R: HostRun>(run: &R) -> Option<Vec<MasterService>> {
    let argv = [crate::service_detail::POSTCONF, "-M"].map(str::to_owned);
    let services = run.run(argv.to_vec()).await;
    services.ok.then(|| parse_master(&services.stdout))?
}

/// What mail programs outside cannot do because no certificate covers the server's host name, with
/// the step that ends it. None where nothing is missing, or will be after the next apply.
pub(crate) async fn closed<R: HostRun>(run: &R, st: &AgentAppState) -> Option<String> {
    let services = master_services(run).await?;
    let (hostname, served) = wanted(st).ok()?;
    // Open without a name of a customer: a certificate was chosen in the mail server's settings.
    if served.own_trusted || (served.names.is_empty() && submission_open(&services)) {
        return None;
    }
    let mut names = served.names.iter().map(|n| n.name.as_str());
    let example = names.clone().find(|n| n.starts_with("mail."));
    let example = example.or_else(|| names.next());
    let own = crate::compiler::parse_api_env_origins().ok()?.2;
    let own = own.as_deref().and_then(|host| host.split(':').next());
    let own = own.filter(|host| is_name(host));
    let covered = panel_certificate().map(|c| c.names).unwrap_or_default();
    // A panel moved to a name of its own has a certificate without the one it was installed with.
    let name = match own {
        Some(own) if covered.is_empty() || covered.iter().any(|n| n == own) => Some(own),
        _ => covered.first().map(String::as_str).or(own),
    };
    Some(host_name_untrusted(
        &hostname,
        example,
        name,
        !covered.is_empty(),
    ))
}

/// Has the mail services read their certificates again: a renewed AutoSSL certificate keeps its
/// file paths, so nothing in their configuration changes.
pub(crate) async fn reload(st: &AgentAppState) -> Result<()> {
    let os = crate::host_packages::profile(st)?;
    if !Path::new(&os.paths.dovecot_dir)
        .join(MAILBOX_CONF)
        .is_file()
    {
        return Ok(());
    }
    for role in [ServiceRole::Dovecot, ServiceRole::Postfix] {
        let reload = HostAction::Systemd {
            verb: "reload-or-restart".to_owned(),
            unit: os.service_unit(role).to_owned(),
        };
        st.executor.run_action(&reload).await?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::slice;

    use super::*;

    #[test]
    fn mail_takes_only_a_panel_certificate_that_mail_programs_accept() {
        let endpoint = |state: &str, key: Value, warnings: Value| {
            json!({
                "state": state, "keyPresent": key, "warnings": warnings,
                "certPath": "/p/fullchain.pem", "keyPath": "/p/privkey.pem",
                "certificate": { "names": ["panel.example.test"], "notAfter": "2027-01-01T00:00:00.000Z" },
            })
        };
        let good = endpoint("observed", json!(true), json!(["expiring"]));
        let taken = usable(&good).expect("one that ends soon still serves");
        assert_eq!(taken.names, ["panel.example.test"]);
        assert_eq!(taken.files.key_file, "/p/privkey.pem");
        for refused in [
            endpoint("missing", json!(true), json!([])),
            endpoint("observed", json!(false), json!(["key-missing"])),
            endpoint("observed", Value::Null, json!([])),
            endpoint("observed", json!(true), json!(["self-signed"])),
            endpoint("observed", json!(true), json!(["expired"])),
            endpoint("observed", json!(true), json!(["not-yet-valid"])),
        ] {
            assert_eq!(usable(&refused), None, "{refused}");
        }
    }

    #[test]
    fn mail_trusts_a_chain_only_to_an_authority_the_server_knows() {
        let dir = crate::test_dir::TestDir::new("xpanel-mail-certificate");
        let (leaf, ca, _) =
            crate::ssl_store::tests::issued_chain(&dir, "Root", "panel.example.test");
        let chain = dir.join("fullchain.pem");
        std::fs::write(&chain, format!("{leaf}{ca}")).unwrap();
        let (chain, root) = (chain.to_string_lossy(), dir.join("Root.pem"));
        assert!(!crate::ssl_store::trusted(&chain, None));
        assert!(crate::ssl_store::trusted(
            &chain,
            Some(&root.to_string_lossy())
        ));
    }

    fn pair(folder: &str) -> MailTls {
        MailTls {
            cert_file: format!("{folder}/fullchain.pem"),
            key_file: format!("{folder}/privkey.pem"),
        }
    }

    fn stored(id: &str) -> MailTls {
        let (cert_file, key_file) = xpanel_os::web::cert_paths(id).unwrap();
        MailTls {
            cert_file,
            key_file,
        }
    }

    pub(crate) const ALICE: &str = "11111111-1111-4111-8111-111111111111";
    pub(crate) const BOB: &str = "22222222-2222-4222-8222-222222222222";
    const NOW: i64 = 1_800_000_000_000;

    /// Two accounts with a mailbox each, at `a.test` and `b.test`, and these certificates: id,
    /// holder, names.
    pub(crate) fn snapshot(certs: &[(&str, Option<&str>, &[&str])]) -> StateSnapshot {
        let account = |id: &str, name: &str| {
            json!({ "id": id, "username": name, "uid": 20001, "gid": 20001,
                "home": format!("/home/{name}"), "primaryDomain": format!("{name}.test"),
                "status": "active", "planId": "p", "contactEmail": "x@example.test",
                "ipv4": "192.0.2.10", "shell": "none", "createdAt": "2026-01-01T00:00:00.000Z" })
        };
        let domain = |id: &str, name: &str| {
            json!({ "id": name, "accountId": id, "name": name, "kind": "primary",
                "parentId": null, "docRoot": "/home/x", "siteType": "static",
                "phpVersion": null, "suspended": false })
        };
        let mailbox = |id: &str, name: &str| {
            json!({ "id": name, "accountId": id, "domainId": name, "login": format!("info@{name}"),
                "passwordHash": "x", "services": { "email": true, "ftp": false, "webdisk": false },
                "mailboxQuotaMb": 100, "ftpDir": "public_html" })
        };
        let certs = certs.iter().map(|(id, holder, names)| {
            json!({ "id": id, "accountId": holder, "names": names, "source": "acme",
                "challenge": null, "notAfter": "2030-01-01T00:00:00.000Z", "autoRenew": true })
        });
        serde_json::from_value(json!({
            "accounts": [account(ALICE, "a"), account(BOB, "b")],
            "domains": [domain(ALICE, "a.test"), domain(BOB, "b.test"), domain(BOB, "pop.a.test")],
            "serviceUsers": [mailbox(ALICE, "a.test"), mailbox(BOB, "b.test")],
            "certificates": certs.collect::<Vec<_>>(),
        }))
        .unwrap()
    }

    const A: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    const B: &str = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
    const S: &str = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";

    fn names(served: &Served) -> Vec<(&str, &MailTls)> {
        let names = served.names.iter();
        names.map(|n| (n.name.as_str(), &n.tls)).collect()
    }

    #[test]
    fn mail_programs_are_told_only_of_servers_they_accept() {
        let told = |certs: &[(&str, Option<&str>, &[&str])], free: bool| {
            let state = snapshot(certs);
            let served = choose(&state, "srv.test", None, NOW, |_| true);
            let domains: Vec<Domain> = state
                .domains
                .iter()
                .map(crate::compiler::to_os_domain)
                .collect();
            let certs = crate::compiler::to_os_certificates(&state.certificates);
            let here = |domain: &str| domain != "pop.a.test";
            autoconfig(&domains, here, &served, "srv.test", &certs, |_| free)
        };
        let settings = |hostname: &str, names: &[(&str, Option<MailTls>)]| MailAutoconfig {
            hostname: hostname.to_owned(),
            names: names
                .iter()
                .map(|(name, tls)| (name.to_string(), tls.clone()))
                .collect(),
        };
        let own: (&str, Option<&str>, &[&str]) = (
            A,
            Some(ALICE),
            &["mail.a.test", "autodiscover.a.test", "a.test"],
        );
        // No certificate covers a mail server's name for `b.test`; the mail of `pop.a.test` is
        // not here.
        let a = settings(
            "mail.a.test",
            &[
                ("autoconfig.a.test", None),
                ("autodiscover.a.test", Some(stored(A))),
            ],
        );
        assert_eq!(
            told(&[own], true),
            [("a.test".to_owned(), a.clone())].into()
        );
        let b = settings("srv.test", &[("autoconfig.b.test", None)]);
        assert_eq!(
            told(&[own, (S, None, &["srv.test"])], true),
            [("a.test".to_owned(), a), ("b.test".to_owned(), b)].into()
        );
        // Another site or account has the names: the domain's own site still answers.
        let site_only = settings("mail.a.test", &[]);
        assert_eq!(
            told(&[own], false),
            [("a.test".to_owned(), site_only)].into()
        );
        assert!(told(&[], true).is_empty());
    }

    #[test]
    fn each_mail_name_gets_a_certificate_of_its_own_account() {
        let state = snapshot(&[
            (A, Some(ALICE), &["a.test", "www.a.test", "mail.a.test"]),
            (B, Some(BOB), &["b.test", "smtp.a.test", "*.a.test"]),
            (S, None, &["srv.test", "imap.b.test"]),
        ]);
        let served = choose(&state, "srv.test", None, NOW, |_| true);
        let (a, b, s) = (stored(A), stored(B), stored(S));
        // `*.a.test` is not the certificate of the account that holds a.test.
        assert_eq!(
            names(&served),
            [
                ("a.test", &a),
                ("b.test", &b),
                ("imap.b.test", &s),
                ("mail.a.test", &a)
            ]
        );
        assert_eq!((served.own.as_ref(), served.own_trusted), (Some(&s), true));

        // `pop.a.test` is a site of the other account.
        let state = snapshot(&[(A, Some(ALICE), &["*.a.test"])]);
        let served = choose(&state, "imap.a.test", None, NOW, |_| true);
        assert_eq!(names(&served), [("mail.a.test", &a), ("smtp.a.test", &a)]);
        // The host name is served before the names of customers.
        assert_eq!((served.own.as_ref(), served.own_trusted), (Some(&a), true));
    }

    #[test]
    fn the_servers_own_name_has_a_pair_whenever_a_customer_has_one() {
        let panel = PanelCertificate {
            names: vec!["panel.test".to_owned()],
            not_after: "2030-01-01T00:00:00.000Z".to_owned(),
            files: pair("/p"),
        };
        let state = snapshot(&[(A, Some(ALICE), &["mail.a.test"])]);
        let served = |panel, whole| choose(&state, "srv.test", panel, NOW, |_| whole);
        let with_panel = served(Some(&panel), true);
        assert_eq!(with_panel.own, Some(panel.files.clone()));
        assert!(!with_panel.own_trusted);
        let alone = served(None, true).own.unwrap();
        assert_eq!(alone.cert_file, DEFAULT_TLS_CERT);
        // Nobody has one, or its files are lost: the ports stay closed.
        let none = served(Some(&panel), false);
        assert_eq!((none.own, none.names.len()), (None, 0));
    }

    #[test]
    fn a_renewal_is_due_and_an_expiry_is_not() {
        let (old, new) = (pair("/g1"), pair("/g2"));
        let wanted = |own: Option<&MailTls>, customers: &[&MailTls]| Served {
            own: own.cloned(),
            own_trusted: own.is_some(),
            names: customers
                .iter()
                .map(|tls| MailName {
                    name: "mail.a.test".to_owned(),
                    tls: (*tls).clone(),
                })
                .collect(),
        };
        // Ordered for the first time, renewed, unchanged.
        assert!(due(&[], &wanted(Some(&new), &[])));
        assert!(due(slice::from_ref(&old), &wanted(Some(&new), &[])));
        assert!(!due(slice::from_ref(&new), &wanted(Some(&new), &[])));
        // The same for a customer's name.
        let served = [old.clone(), old.clone()];
        assert!(due(&served[..1], &wanted(Some(&old), &[&old])));
        assert!(due(&served, &wanted(Some(&old), &[&new])));
        assert!(!due(&served, &wanted(Some(&old), &[&old])));
        // No certificate is left: the ports close only when the named files are lost too.
        assert!(!due(&served, &wanted(None, &[])));
        assert!(!due(&[], &wanted(None, &[])));
    }

    #[test]
    fn both_dovecot_spellings_name_the_files_in_use() {
        let (own, customer) = (pair("/g1"), pair("/c"));
        let names = [MailName {
            name: "mail.a.test".to_owned(),
            tls: customer.clone(),
        }];
        for version in ["24.04", "26.04"] {
            let release = format!("ID=ubuntu\nVERSION_ID=\"{version}\"\n");
            let os = xpanel_os::profile_for_raw(&release).unwrap();
            let render = |tls, names| {
                let postmaster = "postmaster@example.test";
                xpanel_os::mail::render_dovecot_mailbox_conf(&os, postmaster, tls, names)
                    .unwrap()
                    .content
            };
            assert_eq!(
                named(&render(Some(&own), &names)),
                [own.clone(), customer.clone()]
            );
            assert_eq!(named(&render(None, &[])), []);
        }
    }

    #[tokio::test]
    async fn a_customer_is_told_whether_mail_programs_can_send() {
        struct Postfix(Option<&'static str>);
        impl HostRun for Postfix {
            async fn run(&self, _: Vec<String>) -> crate::executor::CommandResult {
                crate::executor::CommandResult {
                    ok: self.0.is_some(),
                    code: 0,
                    stdout: self.0.unwrap_or_default().to_owned(),
                    stderr: String::new(),
                }
            }
            async fn read(&self, _: &str) -> Option<String> {
                None
            }
        }
        let dir = crate::test_dir::TestDir::new("xpanel-mail-access");
        let store = FileDesiredStateStore::new(dir.join("state"));
        let told = async |master| {
            let access = client_access(&Postfix(master), &store, "A.test").await;
            access.unwrap().1
        };
        let closed = "smtp inet n - y - - smtpd\n127.0.0.1:587 inet n - y - - smtpd\n";
        assert_eq!(
            told(Some(closed)).await,
            json!({ "state": "closed", "missingName": "mail.a.test" })
        );
        assert_eq!(told(None).await["state"], "unknown");
        let open = told(Some("465 inet n - y - - smtpd\n")).await;
        assert_eq!(open, json!({ "state": "open", "missingName": null }));

        // Opened by the certificate of another customer, the ports do not help this name.
        let tls = MailTls {
            cert_file: "/c".into(),
            key_file: "/k".into(),
        };
        let name = "mail.b.test".to_owned();
        let served = Served {
            own: Some(tls.clone()),
            own_trusted: false,
            names: vec![MailName { name, tls }],
        };
        assert_eq!(sending(Some(true), false, &served), "untrusted");
        assert_eq!(sending(Some(true), true, &served), "open");
    }

    #[test]
    fn submission_is_open_only_beyond_the_loopback_address() {
        let open = |master: &str| submission_open(&parse_master(master).unwrap());
        let smtp = "smtp inet n - y - - smtpd\n";
        assert!(!open(smtp));
        assert!(!open(&format!(
            "{smtp}127.0.0.1:587 inet n - y - - smtpd\n"
        )));
        assert!(open(&format!("{smtp}587 inet n - y - - smtpd\n")));
        assert!(open(&format!("{smtp}submissions inet n - y - - smtpd\n")));
        assert!(open(&format!("{smtp}192.0.2.1:465 inet n - y - - smtpd\n")));
    }
}
