//! Site health of one account: for each of its domains the DNS answer against the addresses the
//! site is bound to, one request to the site on this server, the saved certificate that covers
//! the name, and the PHP runtime its saved settings need. Nothing is changed. A check that could
//! not run is `unavailable` with its cause, never `ok`.

use std::collections::{BTreeSet, HashMap};
use std::io::ErrorKind;
use std::net::IpAddr;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use futures::StreamExt;
use serde_json::{Value, json};
use xpanel_core::{DomainKind, Result, SiteType};
use xpanel_os::web::{SiteMode, cert_for_name, site_mode};

use crate::account_health::php_runtime;
use crate::account_units::{UnitFailure, account_unit};
use crate::compiler::{to_os_certificates, to_os_domain};
use crate::ports::{AccountRecord, DomainRecord, IpPoolEntry, StateSnapshot, now_iso_millis_utc};
use crate::routes::AgentAppState;

const MAX_DOMAINS: usize = 20;
const CONCURRENCY: usize = 5;
const CERTIFICATE_WARNING_DAYS: i64 = 14;
const DAY_MS: i64 = 86_400_000;
/// A result answers the page's live refreshes for this long while saved state is unchanged.
const CACHE_TTL: Duration = Duration::from_secs(60);
/// "Check again" runs new checks, but not more often than this.
const RECHECK_AFTER: Duration = Duration::from_secs(5);

struct Cached {
    at: Instant,
    revision: u64,
    view: Value,
}

static CACHE: LazyLock<tokio::sync::Mutex<HashMap<String, Cached>>> =
    LazyLock::new(Default::default);

/// The page that fixes what each check finds.
fn check(id: &str, state: &str, cause: &str, detail: Value) -> Value {
    let fix = match id {
        "dns" => "/domains/zone-editor",
        "http" => "/metrics/logs",
        "certificate" => "/security/ssl",
        _ => "/software/php",
    };
    json!({ "id": id, "state": state, "cause": cause, "fix": fix, "detail": detail })
}

/// The address the world reaches `bound` at: its public mapping behind 1:1 NAT, else itself.
fn published(bound: Option<&str>, pool: &[IpPoolEntry]) -> Option<IpAddr> {
    let bound = bound?;
    pool.iter()
        .find(|ip| ip.address == bound)
        .and_then(|ip| ip.public_address.as_deref())
        .unwrap_or(bound)
        .parse()
        .ok()
}

/// Grades the parsed `dig` answers of both address families.
fn dns_check(
    v4: &Value,
    v6: &Value,
    expected4: Option<IpAddr>,
    expected6: Option<IpAddr>,
) -> Value {
    let addresses = |v: &Value| -> BTreeSet<IpAddr> {
        v["records"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| r.as_str()?.parse().ok())
            .collect()
    };
    let (found4, found6) = (addresses(v4), addresses(v6));
    let detail = json!({
        "expected": { "ipv4": expected4, "ipv6": expected6 },
        "found": { "ipv4": found4, "ipv6": found6 },
    });
    let status = |v: &Value| v["status"].as_str().unwrap_or("failed").to_owned();
    let (s4, s6) = (status(v4), status(v6));
    let answered = |s: &str| matches!(s, "answer" | "nodata" | "nxdomain");
    let graded = |state: &str, cause: &str| check("dns", state, cause, detail.clone());
    if !answered(&s4) || !answered(&s6) {
        return graded("unavailable", "lookup_failed");
    }
    if s4 == "nxdomain" || s6 == "nxdomain" {
        return graded("problem", "name_not_found");
    }
    if found4.is_empty() && found6.is_empty() {
        return graded("problem", "no_address");
    }
    if let Some(e) = expected4
        && !found4.contains(&e)
    {
        let cause = if found4.is_empty() {
            "no_ipv4"
        } else {
            "points_elsewhere"
        };
        return graded("problem", cause);
    }
    match expected6 {
        None if !found6.is_empty() => return graded("problem", "ipv6_unexpected"),
        Some(e) if !found6.contains(&e) => {
            let cause = if found6.is_empty() {
                "no_ipv6"
            } else {
                "ipv6_points_elsewhere"
            };
            return graded("problem", cause);
        }
        _ => {}
    }
    if found4.len() > 1 || found6.len() > 1 {
        return graded("problem", "extra_addresses");
    }
    graded("ok", "matches")
}

/// The site that serves a name: an alias is served by its parent.
fn serving<'a>(snap: &'a StateSnapshot, domain: &'a DomainRecord) -> Option<&'a DomainRecord> {
    match domain.kind {
        DomainKind::Alias => snap.domains.iter().find(|d| {
            Some(&d.id) == domain.parent_id.as_ref() && d.account_id == domain.account_id
        }),
        _ => Some(domain),
    }
}

/// The local port that answers for the site, or why this server cannot ask it.
fn probe_port(
    acc: &AccountRecord,
    domain: &DomainRecord,
    serving: Option<&DomainRecord>,
    backend_port: u16,
) -> std::result::Result<u16, &'static str> {
    let serving = serving.ok_or("site_unresolved")?;
    for d in [domain, serving] {
        match site_mode(&acc.account, &to_os_domain(d), None) {
            SiteMode::Suspended => return Err("inactive_site"),
            SiteMode::Redirect => return Err("redirect_site"),
            SiteMode::Backend | SiteMode::Upstream => {}
        }
    }
    match serving.site_type {
        SiteType::Php | SiteType::Static => Ok(backend_port),
        // Applications listen on loopback; a proxy's upstream can be another server.
        SiteType::Node | SiteType::Python => serving
            .upstream
            .as_deref()
            .and_then(|u| xpanel_os::validate::parse_upstream(u, "upstream").ok())
            .filter(|u| u.address_class == xpanel_os::validate::UpstreamAddressClass::Loopback)
            .map(|u| u.port)
            .ok_or("site_unresolved"),
        SiteType::Proxy => Err("proxied_site"),
    }
}

/// The local port that answers for the site, when this server can ask it.
pub(crate) fn port(
    snap: &StateSnapshot,
    acc: &AccountRecord,
    domain: &DomainRecord,
) -> Option<u16> {
    let backend_port = snap.server.as_ref().map_or(0, |s| s.settings.backend_port);
    probe_port(acc, domain, serving(snap, domain), backend_port).ok()
}

/// What the site answers for its first page; nothing when it cannot be asked or does not answer.
pub(crate) async fn answer(
    snap: &StateSnapshot,
    acc: &AccountRecord,
    domain: &DomainRecord,
) -> Option<u16> {
    let port = port(snap, acc, domain)?;
    crate::htaccess_editor::probe_site(&domain.name, port)
        .await
        .ok()
}

fn http_check(status: std::result::Result<u16, &'static str>) -> Value {
    match status {
        Err(cause) => check("http", "unavailable", cause, json!({})),
        Ok(code) => {
            let (state, cause) = match code {
                100..=399 => ("ok", "reachable"),
                400..=499 => ("problem", "client_error"),
                _ => ("problem", "server_error"),
            };
            check("http", state, cause, json!({ "status": code }))
        }
    }
}

pub(crate) fn certificate_check(
    domain: &DomainRecord,
    serving: &DomainRecord,
    snap: &StateSnapshot,
    now_ms: i64,
) -> Value {
    let usable: Vec<_> = snap
        .certificates
        .iter()
        .filter(|c| {
            c.account_id
                .as_ref()
                .is_none_or(|a| *a == domain.account_id)
        })
        .cloned()
        .collect();
    let certificates = to_os_certificates(&usable);
    let graded = |state: &str, cause: &str, detail| check("certificate", state, cause, detail);
    let Some(c) = cert_for_name(
        &domain.name,
        &to_os_domain(domain),
        &to_os_domain(serving),
        &certificates,
    ) else {
        return graded("problem", "missing", json!({}));
    };
    let Some(not_after) = xpanel_os::time_util::parse_iso_millis(&c.not_after) else {
        return graded("unavailable", "invalid_record", json!({}));
    };
    let days_left = (not_after - now_ms).div_euclid(DAY_MS);
    let detail = json!({
        "notAfter": c.not_after, "daysLeft": days_left, "autoRenew": c.auto_renew, "source": c.source,
    });
    if not_after <= now_ms {
        graded("problem", "expired", detail)
    } else if days_left < CERTIFICATE_WARNING_DAYS {
        graded("problem", "expiring", detail)
    } else {
        graded("ok", "valid", detail)
    }
}

/// `runtime` is the `stat` of the binary the saved handler and version run on.
fn php_check(
    serving: &DomainRecord,
    runtime: Option<&(String, std::result::Result<(), ErrorKind>)>,
) -> Value {
    let graded = |state: &str, cause: &str, detail| check("php", state, cause, detail);
    let Some(php) = serving
        .php
        .as_ref()
        .filter(|_| serving.site_type == SiteType::Php)
    else {
        return graded("ok", "not_php", json!({ "siteType": serving.site_type }));
    };
    let detail = json!({ "version": php.version, "handler": php.handler });
    match runtime {
        None => graded("problem", "unsupported", detail),
        Some((_, Ok(()))) => graded("ok", "supported", detail),
        Some((_, Err(ErrorKind::NotFound))) => graded("problem", "not_installed", detail),
        Some((_, Err(_))) => graded("unavailable", "runtime_unread", detail),
    }
}

async fn lookup(state: &AgentAppState, name: &str, rtype: &str) -> Value {
    let argv = crate::network_tools::dig_argv(name, rtype);
    match state.executor.run_command(&argv).await {
        Ok(r) => crate::network_tools::parse_dig(r.code, &r.stdout, rtype),
        Err(_) => json!({ "status": "failed", "records": [] }),
    }
}

async fn domain_row(
    state: &AgentAppState,
    acc: &AccountRecord,
    snap: &StateSnapshot,
    domain: &DomainRecord,
    now_ms: i64,
) -> Value {
    let serving = serving(snap, domain);
    let bound = |own: &Option<String>, of: fn(&DomainRecord) -> &Option<String>| {
        own.clone().or_else(|| serving.and_then(|s| of(s).clone()))
    };
    let v4 = bound(&domain.ipv4, |d| &d.ipv4).unwrap_or_else(|| acc.account.ipv4.clone());
    let v6 = bound(&domain.ipv6, |d| &d.ipv6).or_else(|| acc.account.ipv6.clone());
    let backend_port = snap.server.as_ref().map_or(0, |s| s.settings.backend_port);
    let http = async {
        let status = match probe_port(acc, domain, serving, backend_port) {
            Ok(port) => crate::htaccess_editor::probe_site(&domain.name, port)
                .await
                .map_err(|_| "probe_failed"),
            Err(cause) => Err(cause),
        };
        http_check(status)
    };
    let (a, aaaa, http) = tokio::join!(
        lookup(state, &domain.name, "A"),
        lookup(state, &domain.name, "AAAA"),
        http
    );
    let dns = dns_check(
        &a,
        &aaaa,
        published(Some(&v4), &snap.ip_pool),
        published(v6.as_deref(), &snap.ip_pool),
    );
    let php = match serving {
        None => check("php", "unavailable", "site_unresolved", json!({})),
        Some(s) => {
            let profile = xpanel_os::profile_for_supported_os(&state.os).ok();
            let runtime = s
                .php
                .as_ref()
                .and_then(|p| php_runtime(profile.as_ref()?, p));
            php_check(s, runtime.as_ref())
        }
    };
    let certificate = certificate_check(domain, serving.unwrap_or(domain), snap, now_ms);
    json!({
        "domainId": domain.id, "name": domain.name, "kind": domain.kind,
        "checks": [dns, http, certificate, php],
    })
}

/// The account's Site health page: at most 20 domains, the primary one first.
pub async fn view(state: &AgentAppState, acc: &AccountRecord, recheck: bool) -> Result<Value> {
    let mut view = domains_view(state, acc, recheck).await?;
    let failing = crate::account_units::read(&state.executor, state.store.root_dir()).await;
    view["services"] = services(&acc.account.username, failing.as_deref());
    Ok(view)
}

/// The account's own services that do not run, with the page that manages each. A scheduled task
/// has no name of its own.
fn services(username: &str, failing: Option<&[UnitFailure]>) -> Value {
    let Some(failing) = failing else {
        return json!({ "state": "unavailable", "failing": [] });
    };
    let rows: Vec<Value> = failing
        .iter()
        .filter(|f| f.username == username)
        .filter_map(|f| {
            if f.settings {
                return Some(json!({
                    "unit": f.unit, "kind": "settings", "name": f.unit, "fix": "/domains",
                    "message": f.message,
                }));
            }
            if f.is_path() {
                return Some(json!({
                    "unit": f.unit, "kind": "folder", "name": f.unit, "fix": "/files/manager",
                    "message": f.message,
                }));
            }
            let unit = account_unit(&f.unit)?;
            let (kind, fix) = match unit.family {
                "app" | "appproxy" => ("app", "/software/apps"),
                "ctr" | "ctrns" | "ctrproxy" => ("container", "/software/containers"),
                "cron" => ("cron", "/advanced/cron"),
                "caldav" => ("calendar", "/email/calendars-contacts"),
                "webdisk" | "webdiskd" => ("webDisk", "/files/web-disk"),
                "php-fpm" => ("php", "/software/php"),
                _ => ("cache", "/software/cache"),
            };
            let name = match unit.family {
                "cron" | "webdisk" | "webdiskd" => None,
                _ => Some(unit.name).filter(|n| *n != username),
            };
            Some(json!({
                "unit": f.unit, "kind": kind, "name": name, "fix": fix, "message": f.message,
            }))
        })
        .collect();
    json!({ "state": "read", "failing": rows })
}

async fn domains_view(state: &AgentAppState, acc: &AccountRecord, recheck: bool) -> Result<Value> {
    let revision = state.store.get_revision()?;
    let max_age = if recheck { RECHECK_AFTER } else { CACHE_TTL };
    if let Some(c) = CACHE.lock().await.get(&acc.account.id)
        && c.revision == revision
        && c.at.elapsed() < max_age
    {
        return Ok(c.view.clone());
    }
    let store = state.store.clone();
    let snap = tokio::task::spawn_blocking(move || store.read_snapshot())
        .await
        .map_err(|_| {
            crate::error::xpanel_err(
                xpanel_core::ErrorCode::ServiceUnavailable,
                "the saved configuration could not be read",
            )
        })??;
    let mut domains: Vec<&DomainRecord> = snap
        .domains
        .iter()
        .filter(|d| d.account_id == acc.account.id)
        .collect();
    domains.sort_by_key(|d| (d.kind != DomainKind::Primary, d.name.as_str()));
    let total = domains.len();
    domains.truncate(MAX_DOMAINS);
    let now_ms = crate::host_watch::now_ms();
    let checks: Vec<_> = domains
        .into_iter()
        .map(|d| domain_row(state, acc, &snap, d, now_ms))
        .collect();
    let rows: Vec<Value> = futures::stream::iter(checks)
        .buffered(CONCURRENCY)
        .collect()
        .await;
    let view = json!({
        "context": { "accountId": acc.account.id },
        "checkedAt": now_iso_millis_utc(),
        "truncated": total > rows.len(),
        "total": total,
        "domains": rows,
        "scope": {
            "dns": "system-resolver", "http": "local-site", "certificate": "saved-store",
            "php": "host-runtime",
        },
    });
    let mut cache = CACHE.lock().await;
    cache.retain(|_, c| c.at.elapsed() < CACHE_TTL);
    cache.insert(
        acc.account.id.clone(),
        Cached {
            at: Instant::now(),
            revision,
            view: view.clone(),
        },
    );
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_account_sees_its_own_services_that_do_not_run() {
        let failing = [
            ("alice", "xpanel-cron-alice-3ae0.timer"),
            ("alice", "xpanel-ctr-alice-web.service"),
            ("bob", "xpanel-ctr-bob-web.service"),
            ("alice", "/home/alice/logs"),
        ]
        .map(|(username, unit)| UnitFailure {
            username: username.to_owned(),
            unit: unit.to_owned(),
            message: "bad unit setting".to_owned(),
            file: false,
            settings: false,
        });
        let seen = services("alice", Some(&failing));
        let rows = seen["failing"].as_array().unwrap();
        assert_eq!(
            rows.iter()
                .map(|r| (r["kind"].as_str(), r["name"].as_str(), r["fix"].as_str()))
                .collect::<Vec<_>>(),
            [
                (Some("cron"), None, Some("/advanced/cron")),
                (Some("container"), Some("web"), Some("/software/containers")),
                (
                    Some("folder"),
                    Some("/home/alice/logs"),
                    Some("/files/manager")
                ),
            ]
        );
        assert_eq!(services("alice", None)["state"], "unavailable");
    }

    fn answer(status: &str, records: &[&str]) -> Value {
        json!({ "status": status, "records": records })
    }

    fn ip(s: &str) -> Option<IpAddr> {
        Some(s.parse().unwrap())
    }

    fn verdict(c: &Value) -> (&str, &str) {
        (c["state"].as_str().unwrap(), c["cause"].as_str().unwrap())
    }

    fn domain(value: Value) -> DomainRecord {
        let mut base = json!({
            "id": "d1", "accountId": "a1", "name": "alice.test", "kind": "primary",
            "docRoot": "/home/alice/public_html", "siteType": "static"
        });
        for (k, v) in value.as_object().unwrap() {
            base[k] = v.clone();
        }
        serde_json::from_value(base).unwrap()
    }

    fn account() -> AccountRecord {
        serde_json::from_value(json!({
            "id": "a1", "username": "alice", "uid": 1001, "gid": 1001, "home": "/home/alice",
            "primaryDomain": "alice.test", "planId": "p1", "ownerId": null, "status": "active",
            "suspendReason": null, "contactEmail": "a@alice.test", "ipv4": "192.0.2.1",
            "shell": "none", "createdAt": "2026-01-01T00:00:00Z"
        }))
        .unwrap()
    }

    #[test]
    fn dns_answers_are_graded_against_the_bound_addresses() {
        let none = answer("nodata", &[]);
        let here = answer("answer", &["192.0.2.1"]);
        let e4 = ip("192.0.2.1");
        assert_eq!(
            verdict(&dns_check(&here, &none, e4, None)),
            ("ok", "matches")
        );
        let cases = [
            (
                answer("answer", &["198.51.100.9"]),
                none.clone(),
                None,
                "points_elsewhere",
            ),
            (none.clone(), none.clone(), None, "no_address"),
            (
                answer("nxdomain", &[]),
                answer("nxdomain", &[]),
                None,
                "name_not_found",
            ),
            (
                none.clone(),
                answer("answer", &["2001:db8::1"]),
                None,
                "no_ipv4",
            ),
            (
                here.clone(),
                answer("answer", &["2001:db8::1"]),
                None,
                "ipv6_unexpected",
            ),
            (here.clone(), none.clone(), ip("2001:db8::1"), "no_ipv6"),
            (
                answer("answer", &["192.0.2.1", "192.0.2.2"]),
                none.clone(),
                None,
                "extra_addresses",
            ),
        ];
        for (a, aaaa, e6, cause) in cases {
            assert_eq!(verdict(&dns_check(&a, &aaaa, e4, e6)), ("problem", cause));
        }
        // The same IPv6 address in another notation is the same address.
        let long = answer("answer", &["2001:db8:0:0::1"]);
        assert_eq!(
            dns_check(&here, &long, e4, ip("2001:db8::1"))["state"],
            "ok"
        );
        for failed in ["timeout", "servfail", "failed"] {
            let c = dns_check(&here, &answer(failed, &[]), e4, None);
            assert_eq!(verdict(&c), ("unavailable", "lookup_failed"));
        }
    }

    #[test]
    fn a_server_behind_nat_expects_its_public_address_in_dns() {
        let pool: Vec<IpPoolEntry> = serde_json::from_value(json!([
            { "address": "10.0.0.5", "version": 4, "publicAddress": "203.0.113.5" },
            { "address": "10.0.0.6", "version": 4 }
        ]))
        .unwrap();
        assert_eq!(published(Some("10.0.0.5"), &pool), ip("203.0.113.5"));
        assert_eq!(published(Some("10.0.0.6"), &pool), ip("10.0.0.6"));
        assert_eq!(published(None, &pool), None);
    }

    #[test]
    fn only_a_site_this_server_answers_for_is_probed() {
        let acc = account();
        let port = |d: &DomainRecord| probe_port(&acc, d, Some(d), 8080);
        assert_eq!(port(&domain(json!({}))), Ok(8080));
        assert_eq!(
            port(&domain(
                json!({ "siteType": "node", "upstream": "http://127.0.0.1:3000" })
            )),
            Ok(3000)
        );
        assert_eq!(
            port(&domain(json!({ "suspended": true }))),
            Err("inactive_site")
        );
        assert_eq!(
            port(&domain(
                json!({ "redirect": { "to": "https://b.test", "code": 301 } })
            )),
            Err("redirect_site")
        );
        assert_eq!(
            port(&domain(
                json!({ "siteType": "proxy", "upstream": "http://203.0.113.8" })
            )),
            Err("proxied_site")
        );
        let alias = domain(json!({ "kind": "alias", "parentId": "gone" }));
        assert_eq!(probe_port(&acc, &alias, None, 8080), Err("site_unresolved"));
        assert_eq!(verdict(&http_check(Ok(301))), ("ok", "reachable"));
        assert_eq!(verdict(&http_check(Ok(404))), ("problem", "client_error"));
        assert_eq!(verdict(&http_check(Ok(503))), ("problem", "server_error"));
        assert_eq!(
            verdict(&http_check(Err("probe_failed"))),
            ("unavailable", "probe_failed")
        );
    }

    #[test]
    fn certificates_of_another_account_never_count() {
        let now = xpanel_os::time_util::parse_iso_millis("2026-12-20T00:00:00Z").unwrap();
        let d = domain(json!({}));
        let graded = |account: &str, not_after: &str| {
            let snap: StateSnapshot = serde_json::from_value(json!({ "certificates": [{
                "id": "c1", "accountId": account, "names": ["alice.test"], "notAfter": not_after
            }] }))
            .unwrap();
            let c = certificate_check(&d, &d, &snap, now);
            (
                c["state"].as_str().unwrap().to_owned(),
                c["cause"].as_str().unwrap().to_owned(),
            )
        };
        let of = |s: &str, c: &str| (s.to_owned(), c.to_owned());
        assert_eq!(graded("a1", "2027-03-01T00:00:00Z"), of("ok", "valid"));
        assert_eq!(
            graded("a1", "2026-12-30T00:00:00Z"),
            of("problem", "expiring")
        );
        assert_eq!(
            graded("a1", "2026-12-19T00:00:00Z"),
            of("problem", "expired")
        );
        assert_eq!(graded("a1", "soon"), of("unavailable", "invalid_record"));
        assert_eq!(
            graded("a2", "2027-03-01T00:00:00Z"),
            of("problem", "missing")
        );
    }

    #[test]
    fn php_is_ok_only_with_its_runtime_on_the_host() {
        let php =
            domain(json!({ "siteType": "php", "php": { "version": "8.1", "handler": "fpm" } }));
        let bin = |r| Some(("/usr/sbin/php-fpm8.1".to_owned(), r));
        let graded = |r: Option<(String, std::result::Result<(), ErrorKind>)>| {
            php_check(&php, r.as_ref())["cause"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        assert_eq!(graded(bin(Ok(()))), "supported");
        assert_eq!(graded(bin(Err(ErrorKind::NotFound))), "not_installed");
        assert_eq!(
            graded(bin(Err(ErrorKind::PermissionDenied))),
            "runtime_unread"
        );
        assert_eq!(graded(None), "unsupported");
        assert_eq!(php_check(&domain(json!({})), None)["cause"], "not_php");
    }
}
