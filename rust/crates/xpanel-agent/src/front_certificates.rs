//! The certificates a server in front of this one shows for the sites here, such as the old server
//! of a moved account that passes its visitors on: it keeps a copy of its own, which ends unless
//! somebody gives it each renewed one.

use std::net::IpAddr;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use ipnet::IpNet;
use xpanel_core::validation::{cidr_contains, parse_cidr};

use crate::autossl::openssl_date_to_iso;
use crate::crypto_util::base64_encode;
use crate::executor::LinuxHostExecutor;
use crate::ports::StateSnapshot;

/// A certificate is replaced once in weeks, and each read opens a connection for every name.
const EVERY: Duration = Duration::from_secs(12 * 3600);

/// A certificate in front, by the name it was asked for.
#[derive(Debug, Clone)]
pub struct Shown {
    pub account_id: String,
    pub name: String,
    pub not_after: String,
}

struct Reads {
    /// The servers in front it was read for.
    fronts: Vec<IpNet>,
    started: Option<Instant>,
    shown: Option<Vec<Shown>>,
}

static READS: Mutex<Reads> = Mutex::new(Reads {
    fronts: Vec::new(),
    started: None,
    shown: None,
});

/// What the trusted proxies of this server showed at the last read, which this starts again in the
/// background when it is old or the list of them changed. `None` before the first one ended.
pub fn shown(root: &Path, snapshot: &StateSnapshot) -> Option<Vec<Shown>> {
    let fronts: Vec<IpNet> = crate::compiler::trusted_proxies(root)
        .ok()?
        .iter()
        .filter_map(|cidr| parse_cidr(cidr))
        .collect();
    if fronts.is_empty() {
        return Some(Vec::new());
    }
    let mut reads = READS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if reads.fronts != fronts {
        *reads = Reads {
            fronts: fronts.clone(),
            started: None,
            shown: None,
        };
    }
    if reads.started.is_none_or(|at| at.elapsed() >= EVERY) {
        reads.started = Some(Instant::now());
        let sites = snapshot
            .domains
            .iter()
            .filter(|d| d.certificate_id.is_some() && !d.name.starts_with("*."))
            .map(|d| (d.account_id.clone(), d.name.clone()))
            .collect();
        let before = reads.shown.clone().unwrap_or_default();
        tokio::spawn(async move {
            let shown = read(sites, &fronts, before).await;
            let mut reads = READS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if reads.fronts == fronts {
                reads.shown = Some(shown);
            }
        });
    }
    reads.shown.clone()
}

/// A name that did not answer keeps what it showed `before`: an alert about it stays open.
async fn read(
    sites: Vec<(String, String)>,
    fronts: &[IpNet],
    mut before: Vec<Shown>,
) -> Vec<Shown> {
    let mut out = Vec::new();
    for (account_id, name) in sites {
        let not_after = match tokio::net::lookup_host((name.as_str(), 443)).await {
            Ok(found) => {
                let found: Vec<IpAddr> = found.map(|at| at.ip()).collect();
                let Some(front) = in_front(&found, fronts) else {
                    continue;
                };
                ends(&front.to_string(), &name).await
            }
            Err(_) => None,
        };
        match not_after {
            Some(not_after) => out.push(Shown {
                account_id,
                name,
                not_after,
            }),
            None => {
                let last = before.iter().position(|b| b.name == name);
                out.extend(last.map(|at| before.swap_remove(at)));
            }
        }
    }
    out
}

/// The first address of a name that is a server in front of this one.
fn in_front(found: &[IpAddr], fronts: &[IpNet]) -> Option<IpAddr> {
    found
        .iter()
        .find(|ip| fronts.iter().any(|front| cidr_contains(front, ip)))
        .copied()
}

/// When the certificate that the server at `address` shows for `name` ends.
async fn ends(address: &str, name: &str) -> Option<String> {
    let leaf = crate::transfer_source::presented_leaf(address, name, 443)
        .await
        .ok()?;
    let pem = format!(
        "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
        base64_encode(&leaf)
    );
    let said = LinuxHostExecutor::with_limits(10_000, 4096)
        .run_command_input(
            &["/usr/bin/openssl", "x509", "-noout", "-enddate"].map(str::to_owned),
            None,
            Some(pem.as_bytes()),
        )
        .await
        .ok()?;
    openssl_date_to_iso(said.stdout.lines().next()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_name_that_does_not_answer_keeps_its_last_certificate() {
        let last = Shown {
            account_id: "a1".into(),
            name: "alice.invalid".into(),
            not_after: "2026-10-11T00:00:00Z".into(),
        };
        let sites = ["alice.invalid", "new.invalid"].map(|n| ("a1".to_owned(), n.to_owned()));
        let shown = read(sites.into(), &[], vec![last]).await;
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].not_after, "2026-10-11T00:00:00Z");
    }

    #[test]
    fn only_a_trusted_proxy_is_a_server_in_front() {
        let fronts = [
            parse_cidr("198.51.100.0/24").unwrap(),
            parse_cidr("2001:db8::7").unwrap(),
        ];
        let ips =
            |list: &[&str]| -> Vec<IpAddr> { list.iter().map(|a| a.parse().unwrap()).collect() };
        assert_eq!(in_front(&ips(&["192.0.2.10"]), &fronts), None);
        assert_eq!(
            in_front(&ips(&["192.0.2.10", "198.51.100.9"]), &fronts),
            Some("198.51.100.9".parse().unwrap())
        );
        assert_eq!(
            in_front(&ips(&["2001:db8::7"]), &fronts),
            Some("2001:db8::7".parse().unwrap())
        );
    }
}
