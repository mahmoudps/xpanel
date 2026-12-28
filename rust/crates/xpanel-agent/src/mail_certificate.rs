//! The certificate mail programs get for the server's host name. The panel's own one, which
//! `xpanel-ctl tls` orders and renews, counts beside the stored ones; Dovecot and Postfix read it
//! where it lies, so no second copy of its key exists.

use std::path::Path;
use std::sync::{Mutex, PoisonError};

use serde_json::Value;
use xpanel_core::Result;
use xpanel_os::mail::{MailTls, PanelCertificate, mail_hostname_tls, submission_closed};
use xpanel_os::time_util::now_epoch_millis;
use xpanel_os::types::{Certificate, ServiceRole};

use crate::dns_host::HostRun;
use crate::executor::HostAction;
use crate::mail_server::{MasterService, parse_master};
use crate::routes::AgentAppState;

pub const INTERVAL_SECS: u64 = 60;

/// The file of the mail configuration that names the pair in use.
const MAILBOX_CONF: &str = "conf.d/11-xpanel-mailboxes.conf";

/// The pair both mail services serve. Without one Dovecot keeps the distribution's own and
/// submission stays closed to the outside.
pub(crate) fn chosen(hostname: &str, certs: &[Certificate], now_ms: i64) -> Option<MailTls> {
    mail_hostname_tls(hostname, certs, panel_certificate().as_ref(), now_ms).filter(on_disk)
}

fn on_disk(pair: &MailTls) -> bool {
    Path::new(&pair.cert_file).is_file() && Path::new(&pair.key_file).is_file()
}

/// The panel's certificate, when mail programs trust it.
pub(crate) fn panel_certificate() -> Option<PanelCertificate> {
    let endpoint = crate::service_detail::observed_panel_endpoint(None);
    usable(&endpoint).filter(|c| crate::ssl_store::trusted(&c.files.cert_file, None))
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
        names: names.iter().filter_map(text).collect(),
        not_after: text(&endpoint["certificate"]["notAfter"])?,
        files: MailTls {
            cert_file: text(&endpoint["certPath"])?,
            key_file: text(&endpoint["keyPath"])?,
        },
    })
}

/// The certificate file a mailbox configuration names, in the spelling of either Dovecot.
fn named(conf: &str) -> Option<&str> {
    conf.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        matches!(key.trim(), "ssl_cert" | "ssl_server_cert_file")
            .then(|| value.trim().trim_start_matches('<'))
    })
}

/// Whether the mail configuration must be written again: another certificate is due, or the one it
/// names is gone and the services could not start with it. One that only expired stays named, since
/// taking it away would close the submission ports.
fn due(named: Option<&str>, wanted: Option<&str>, named_exists: bool) -> bool {
    match wanted {
        Some(_) => named != wanted,
        None => named.is_some() && !named_exists,
    }
}

/// Gives mail the panel's certificate after `xpanel-ctl tls` ordered or renewed it, which changes
/// nothing in the saved state.
pub async fn tick(st: &AgentAppState) -> Result<String> {
    // The panel's file and whether the one mail names exists, as the last run left them.
    static SEEN: Mutex<Option<(Option<String>, bool)>> = Mutex::new(None);
    let os = crate::host_packages::profile(st)?;
    let conf = Path::new(&os.paths.dovecot_dir).join(MAILBOX_CONF);
    let Ok(conf) = std::fs::read_to_string(conf) else {
        return Ok("no mail is configured".to_owned());
    };
    let named = named(&conf);
    let named_exists = named.is_some_and(|file| Path::new(file).is_file());
    let panel = usable(&crate::service_detail::observed_panel_endpoint(None));
    let seen = Some((panel.map(|c| c.files.cert_file), named_exists));
    if *SEEN.lock().unwrap_or_else(PoisonError::into_inner) == seen {
        return Ok("nothing changed".to_owned());
    }
    let wanted = wanted(st)?.1;
    let due = due(
        named,
        wanted.as_ref().map(|pair| pair.cert_file.as_str()),
        named_exists,
    );
    if due {
        st.reconciler
            .reconcile_async(false, "system:mail-certificate", Default::default())
            .await?;
    }
    *SEEN.lock().unwrap_or_else(PoisonError::into_inner) = seen;
    Ok(if due {
        "mail was given its certificate".to_owned()
    } else {
        "mail has its certificate".to_owned()
    })
}

/// The saved host name and the pair mail serves for it.
fn wanted(st: &AgentAppState) -> Result<(String, Option<MailTls>)> {
    let snapshot = st.store.read_snapshot()?;
    let hostname = snapshot.server.map(|s| s.settings.hostname);
    let hostname = hostname.unwrap_or_else(|| "localhost".to_owned());
    let certs = crate::compiler::to_os_certificates(&snapshot.certificates);
    let pair = chosen(&hostname, &certs, now_epoch_millis());
    Ok((hostname, pair))
}

/// Whether Postfix takes letters of mail programs outside this server.
fn submission_open(services: &[MasterService]) -> bool {
    services.iter().any(|s| {
        let (address, port) = s.service.rsplit_once(':').unwrap_or(("", &s.service));
        matches!(port, "submission" | "587" | "submissions" | "smtps" | "465")
            && !matches!(address, "127.0.0.1" | "[::1]" | "localhost")
    })
}

/// What keeps mail programs outside from sending, with the step that ends it. None where they can,
/// or will after the next apply.
pub(crate) async fn closed<R: HostRun>(run: &R, st: &AgentAppState) -> Option<String> {
    let argv = [crate::service_detail::POSTCONF, "-M"].map(str::to_owned);
    let services = run.run(argv.to_vec()).await;
    if !services.ok || submission_open(&parse_master(&services.stdout)?) {
        return None;
    }
    let (hostname, pair) = wanted(st).ok()?;
    if pair.is_some() {
        return None;
    }
    let own = crate::compiler::parse_api_env_origins().ok()?.2;
    let own = own.as_deref().and_then(|host| host.split(':').next());
    let covered = panel_certificate().map(|c| c.names).unwrap_or_default();
    // A panel moved to a name of its own has a certificate without the one it was installed with.
    let name = match own {
        Some(own) if covered.is_empty() || covered.iter().any(|n| n == own) => Some(own),
        _ => covered.first().map(String::as_str).or(own),
    };
    Some(submission_closed(&hostname, name, !covered.is_empty()))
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
mod tests {
    use serde_json::json;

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

    #[test]
    fn a_renewal_or_a_lost_file_is_due_and_an_expiry_is_not() {
        let (old, new) = (Some("/g1/fullchain.pem"), Some("/g2/fullchain.pem"));
        // Ordered for the first time, renewed, unchanged.
        assert!(due(None, new, false));
        assert!(due(old, new, true));
        assert!(!due(new, new, true));
        // No certificate is left: the ports close only when the named file is gone too.
        assert!(!due(old, None, true));
        assert!(due(old, None, false));
        assert!(!due(None, None, false));
    }

    #[test]
    fn both_dovecot_spellings_name_the_file_in_use() {
        let pair = MailTls {
            cert_file: "/g1/fullchain.pem".to_owned(),
            key_file: "/g1/privkey.pem".to_owned(),
        };
        for version in ["24.04", "26.04"] {
            let release = format!("ID=ubuntu\nVERSION_ID=\"{version}\"\n");
            let os = xpanel_os::profile_for_raw(&release).unwrap();
            let render = |tls| {
                xpanel_os::mail::render_dovecot_mailbox_conf(&os, "postmaster@example.test", tls)
                    .unwrap()
                    .content
            };
            assert_eq!(named(&render(Some(&pair))), Some("/g1/fullchain.pem"));
            assert_eq!(named(&render(None)), None);
        }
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
