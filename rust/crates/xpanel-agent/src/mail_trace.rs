//! Mail route trace: the route Postfix would take for one address, from saved state and live
//! DNS, naming the step that fails. No message is sent; a remote host is only asked for its
//! SMTP greeting.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use xpanel_core::{AccountStatus, ErrorCode, Result};
use xpanel_os::mail_routing::{DefaultAddress, DomainRouting};

use crate::error::xpanel_err;
use crate::executor::LinuxHostExecutor;
use crate::mail_policy::read_saved;
use crate::mail_quality::{Answer, DIG, Lookups};
use crate::ports::{StateSnapshot, now_iso_millis_utc};

const HOSTS_MAX: usize = 5;
const CONNECTS_MAX: usize = 3;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);

/// The local route of a hosted address, or None when the domain's mail goes elsewhere.
/// `(route, destination)`; `not-accepted` names an address the server refuses.
pub fn local_route(
    address: &str,
    mailbox: bool,
    routing: Option<&DomainRouting>,
) -> (&'static str, Option<String>) {
    if mailbox {
        return ("local-mailbox", None);
    }
    let local = address.split_once('@').map_or("", |(l, _)| l);
    let Some(r) = routing else {
        return ("not-accepted", None);
    };
    if let Some((_, to)) = r.forwarders.iter().find(|(l, _)| l == local) {
        return (
            "forwarder",
            Some(to.iter().take(5).cloned().collect::<Vec<_>>().join(", ")),
        );
    }
    if r.rejects.iter().any(|(l, _)| l == local) {
        return ("not-accepted", None);
    }
    if r.lists.iter().any(|(l, _)| l == local) {
        return ("mailing-list", None);
    }
    if let Some(d) = &r.domain_forward {
        return ("domain-forwarder", Some(d.clone()));
    }
    match &r.default_address {
        Some(DefaultAddress::Forward(to)) => ("default-address", Some(to.clone())),
        Some(DefaultAddress::Discard) => ("default-address", None),
        _ => ("not-accepted", None),
    }
}

/// dig(1) +adflag: the ad flag is the resolver's validation answer.
pub fn dnssec_flag(stdout: &str) -> &'static str {
    let flags = stdout.lines().find_map(|l| {
        l.strip_prefix(";; flags: ")
            .and_then(|r| r.split_once(';'))
            .map(|(f, _)| f.to_owned())
    });
    match flags {
        None => "unknown",
        Some(f) if f.split(' ').any(|x| x == "ad") => "validated",
        Some(_) => "not-validated",
    }
}

/// `dig +short MX` lines as (priority, host); the null MX "0 ." keeps an empty host.
pub fn mx_records(lines: &[String]) -> Vec<(u16, String)> {
    lines
        .iter()
        .filter_map(|l| {
            let (p, h) = l.split_once(' ')?;
            Some((
                p.parse().ok()?,
                h.trim().trim_end_matches('.').to_ascii_lowercase(),
            ))
        })
        .collect()
}

fn routing_plan(snapshot: &StateSnapshot) -> xpanel_os::mail_routing::RoutingPlan {
    let active: std::collections::BTreeSet<&str> = snapshot
        .accounts
        .iter()
        .filter(|a| a.account.status != AccountStatus::Terminating)
        .map(|a| a.account.id.as_str())
        .collect();
    let mut ctx = xpanel_os::mail_routing::RoutingContext::default();
    for d in snapshot
        .domains
        .iter()
        .filter(|d| active.contains(d.account_id.as_str()))
    {
        ctx.domain_owner
            .insert(d.name.to_ascii_lowercase(), d.account_id.clone());
    }
    for u in snapshot.service_users.iter().filter(|u| u.services.email) {
        let login = u.login.to_ascii_lowercase();
        ctx.mailbox_id.insert(login.clone(), u.id.clone());
        ctx.mailbox_owner.insert(login, u.account_id.clone());
    }
    let records = |key: &str| -> Vec<Value> {
        snapshot
            .mail_routing
            .as_ref()
            .and_then(|r| r[key].as_array())
            .cloned()
            .unwrap_or_default()
    };
    let (f, df, da, fl, v, a, ml, sp) = (
        records("forwarders"),
        records("domainForwarders"),
        records("defaultAddresses"),
        records("filters"),
        records("vacations"),
        records("autoresponders"),
        records("mailingLists"),
        records("spamPolicies"),
    );
    xpanel_os::mail_routing::plan_mail_routing(
        &ctx,
        &xpanel_os::mail_routing::RoutingRecords {
            forwarders: &f,
            domain_forwarders: &df,
            default_addresses: &da,
            filters: &fl,
            vacations: &v,
            autoresponders: &a,
            mailing_lists: &ml,
            spam_policies: &sp,
        },
    )
}

/// RFC 5321 4.2: a 220 reply opens the session; anything else refuses it. Nothing is sent.
async fn greeting(ip: IpAddr) -> bool {
    let attempt = async {
        let mut s = tokio::net::TcpStream::connect(SocketAddr::new(ip, 25))
            .await
            .ok()?;
        let mut buf = [0u8; 3];
        s.read_exact(&mut buf).await.ok()?;
        Some(&buf == b"220")
    };
    tokio::time::timeout(CONNECT_TIMEOUT, attempt)
        .await
        .ok()
        .flatten()
        .unwrap_or(false)
}

/// `POST /host/mail/trace` with exactly one address.
pub async fn trace(
    executor: &LinuxHostExecutor,
    state_root: &std::path::Path,
    snapshot: &StateSnapshot,
    body: &Value,
) -> Result<Value> {
    let address = body
        .as_object()
        .filter(|o| o.len() == 1)
        .and_then(|o| o["address"].as_str())
        .filter(|a| a.len() <= 254)
        .map(|a| a.trim().to_ascii_lowercase())
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "one destination address is required"))?;
    let mut steps: Vec<Value> = Vec::new();
    let mut out = json!({
        "address": address, "dnssec": "unknown", "hosts": [], "relayHost": null,
        "destination": null, "observedAt": now_iso_millis_utc(),
    });
    let finish = |mut out: Value, steps: Vec<Value>, route: &str, failed: Option<(&str, &str)>| {
        let mut steps = steps;
        if let Some((step, reason)) = failed {
            steps.push(json!({ "step": step, "state": "failed", "reason": reason }));
        }
        out["route"] = json!(route);
        out["deliverable"] = json!(failed.is_none());
        out["failedStep"] = json!(failed.map(|f| f.0));
        out["steps"] = json!(steps);
        Ok(out)
    };
    let passed = |step: &str| json!({ "step": step, "state": "passed", "reason": null });
    if !xpanel_os::mail_policy::is_address(&address) {
        return finish(out, steps, "remote", Some(("address", "invalid_address")));
    }
    steps.push(passed("address"));
    let domain = address.rsplit_once('@').map_or("", |(_, d)| d).to_owned();
    let policy = read_saved(state_root, snapshot)?;
    let remote_mode = policy.sections.get("routing").is_some_and(|r| {
        r["domains"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|row| row["domain"] == domain.as_str() && row["mode"] == "remote")
    });
    let hosted = snapshot
        .domains
        .iter()
        .any(|d| d.name.eq_ignore_ascii_case(&domain));
    if hosted && !remote_mode {
        let mailbox = snapshot
            .service_users
            .iter()
            .any(|u| u.services.email && u.login.eq_ignore_ascii_case(&address));
        let plan = routing_plan(snapshot);
        let (route, destination) = local_route(&address, mailbox, plan.domains.get(&domain));
        if route == "not-accepted" {
            return finish(
                out,
                steps,
                route,
                Some(("local-route", "unknown_recipient")),
            );
        }
        out["destination"] = json!(destination);
        steps.push(passed("local-route"));
        return finish(out, steps, route, None);
    }
    let relay = policy
        .sections
        .get("relay")
        .filter(|r| r["enabled"] == true)
        .and_then(|r| r["host"].as_str().map(str::to_owned));
    let route = if relay.is_some() {
        "relay-host"
    } else {
        "remote"
    };
    out["relayHost"] = json!(relay);
    if !std::path::Path::new(DIG).exists() {
        return Err(crate::error::host_gated(
            "dig is not installed on this server, so the remote route cannot be traced",
        ));
    }
    let argv: Vec<String> = [
        DIG,
        "+time=3",
        "+tries=1",
        "+adflag",
        "+noall",
        "+comments",
        "MX",
        &domain,
    ]
    .map(str::to_owned)
    .into();
    if let Ok(r) = executor.run_command(&argv).await
        && r.ok
    {
        out["dnssec"] = json!(dnssec_flag(&r.stdout));
    }
    let mut dns = Lookups::new(executor, Duration::from_secs(20));
    let records = match dns.dig("MX", &domain).await {
        Answer::Records(r) => mx_records(&r),
        _ => {
            return finish(
                out,
                steps,
                route,
                Some(("remote-domain-lookup", "lookup_failed")),
            );
        }
    };
    // RFC 7505: a single "0 ." record says the domain accepts no mail.
    if records.len() == 1 && records[0].1.is_empty() {
        return finish(out, steps, route, Some(("remote-domain-lookup", "null_mx")));
    }
    let mut list = records.clone();
    list.sort_by_key(|r| r.0);
    // RFC 5321 5.1: without MX records the domain itself is the mail host.
    if list.is_empty() {
        list.push((0, domain.clone()));
    }
    let mut hosts = Vec::new();
    for (priority, host) in list.into_iter().take(HOSTS_MAX) {
        let addresses: Vec<IpAddr> = dns.addresses(&host).await.unwrap_or_default();
        hosts.push((
            host,
            priority,
            addresses.into_iter().take(8).collect::<Vec<_>>(),
            Value::Null,
        ));
    }
    let hosts_json = |hosts: &[(String, u16, Vec<IpAddr>, Value)]| {
        json!(hosts.iter().map(|(h, p, a, c)| json!({
            "host": h, "priority": p, "addresses": a.iter().map(ToString::to_string).collect::<Vec<_>>(), "connected": c,
        })).collect::<Vec<_>>())
    };
    if hosts.iter().all(|h| h.2.is_empty()) {
        out["hosts"] = hosts_json(&hosts);
        let (step, reason) = if records.is_empty() {
            ("remote-domain-lookup", "no_mx_or_address")
        } else {
            ("remote-host-address", "host_has_no_address")
        };
        return finish(out, steps, route, Some((step, reason)));
    }
    steps.push(passed("remote-domain-lookup"));
    steps.push(passed("remote-host-address"));
    // A smart host carries the mail, so the destination's own port 25 says nothing about this server.
    if relay.is_some() {
        out["hosts"] = hosts_json(&hosts);
        return finish(out, steps, route, None);
    }
    let mut tried = 0;
    for h in &mut hosts {
        for ip in h.2.clone() {
            if tried >= CONNECTS_MAX {
                break;
            }
            tried += 1;
            let ok = greeting(ip).await;
            h.3 = json!(ok);
            if ok {
                steps.push(passed("remote-host-connect"));
                out["hosts"] = hosts_json(&hosts);
                return finish(out, steps, route, None);
            }
        }
    }
    out["hosts"] = hosts_json(&hosts);
    finish(
        out,
        steps,
        route,
        Some(("remote-host-connect", "no_smtp_greeting")),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_routes_follow_the_saved_routing() {
        let r = DomainRouting {
            forwarders: vec![(
                "sales".into(),
                vec!["a@x.example".into(), "b@y.example".into()],
            )],
            rejects: vec![("old".into(), "gone".into())],
            lists: vec![("team".into(), vec![])],
            default_address: Some(DefaultAddress::Forward("catch@alice.example".into())),
            ..Default::default()
        };
        assert_eq!(
            local_route("x@alice.example", true, None).0,
            "local-mailbox"
        );
        assert_eq!(
            local_route("sales@alice.example", false, Some(&r)),
            ("forwarder", Some("a@x.example, b@y.example".into()))
        );
        assert_eq!(
            local_route("old@alice.example", false, Some(&r)).0,
            "not-accepted"
        );
        assert_eq!(
            local_route("team@alice.example", false, Some(&r)).0,
            "mailing-list"
        );
        assert_eq!(
            local_route("who@alice.example", false, Some(&r)),
            ("default-address", Some("catch@alice.example".into()))
        );
        assert_eq!(
            local_route("who@alice.example", false, None).0,
            "not-accepted"
        );
    }

    #[test]
    fn dig_answers_are_read() {
        assert_eq!(dnssec_flag(";; flags: qr rd ra ad; QUERY: 1"), "validated");
        assert_eq!(dnssec_flag(";; flags: qr rd ra; QUERY: 1"), "not-validated");
        assert_eq!(dnssec_flag(""), "unknown");
        assert_eq!(
            mx_records(&["10 mx1.example.com.".into(), "0 .".into()]),
            [(10, "mx1.example.com".to_owned()), (0, String::new())]
        );
    }
}
