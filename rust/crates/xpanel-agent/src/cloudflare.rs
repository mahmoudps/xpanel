//! Account Cloudflare: which of an account's domains the server administrator linked to a
//! Cloudflare zone, the linked zone's state and records beside the server's, and a full cache
//! purge of a linked zone, all through the official v4 API.
//! The API token stays in the root-only provider file; it reaches curl only in the config on
//! stdin, pinned to a checked public address, and no answer ever carries it.

use std::path::Path;

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};

use crate::alerts::{HttpsRequest, curl_config, public_address};
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::LinuxHostExecutor;
use crate::ports::now_iso_utc;
use xpanel_state::monitoring_alerts::https_target;

pub const API: &str = "https://api.cloudflare.com/client/v4";
/// Saved by the server's DNS provider tools (`/api/server/sec/dns-providers`).
pub const PROVIDERS_FILE: &str = "server/security-tools/dns-providers.json";

fn providers(root: &Path) -> Result<Value> {
    Ok(
        crate::state_store::read_json_if_exists::<Value>(&root.join(PROVIDERS_FILE))?
            .unwrap_or_else(|| json!({ "accounts": [], "links": [] })),
    )
}

fn link_of<'a>(file: &'a Value, domain: &str) -> Option<&'a Value> {
    file.get("links")?
        .as_array()?
        .iter()
        .find(|l| l.get("domain").and_then(Value::as_str) == Some(domain))
}

/// `GET /api/account/sec/cloudflare`: every domain of the account, sorted, with its link.
pub fn domains(root: &Path, owned: &[String]) -> Result<Value> {
    let file = providers(root)?;
    let mut names = owned.to_vec();
    names.sort();
    let rows: Vec<Value> = names
        .iter()
        .map(|domain| {
            let zone = link_of(&file, domain).and_then(|l| l.get("zoneId").cloned());
            json!({ "domain": domain, "linked": zone.is_some(), "zoneId": zone.unwrap_or(Value::Null) })
        })
        .collect();
    Ok(json!({ "domains": rows }))
}

fn unchanged(code: ErrorCode, message: &str, reason: &str) -> xpanel_core::XpanelError {
    xpanel_err_detail(
        code,
        message,
        &[("stateChanged", json!(false)), ("reason", json!(reason))],
    )
}

fn unknown_outcome() -> xpanel_core::XpanelError {
    xpanel_err_detail(
        ErrorCode::ServiceUnavailable,
        "the purge outcome is unknown; check the Cloudflare dashboard before retrying",
        &[
            ("stateChanged", json!(true)),
            ("verificationRequired", json!(true)),
            ("unknownOutcome", json!(true)),
        ],
    )
}

/// The form of a Cloudflare API token; nothing else is sent as one. An older token is 40
/// characters; a newer one has a prefix (`cfut_`, `cfat_`) and a checksum whose length Cloudflare
/// does not publish.
pub(crate) fn is_token(token: &str) -> bool {
    (40..=128).contains(&token.len())
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// The zone id and API token of a linked domain the account owns.
pub fn linked_zone(root: &Path, owned: &[String], domain: &str) -> Result<(String, String)> {
    if !owned.iter().any(|d| d == domain) {
        return Err(xpanel_err(ErrorCode::NotFound, "domain not found"));
    }
    let file = providers(root)?;
    let not_linked = || {
        unchanged(
            ErrorCode::PreconditionFailed,
            "this domain is not connected to Cloudflare; the server administrator connects domains",
            "not_linked",
        )
    };
    let link = link_of(&file, domain).ok_or_else(not_linked)?;
    let zone_id = link
        .get("zoneId")
        .and_then(Value::as_str)
        .filter(|z| z.len() == 32 && z.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .ok_or_else(|| {
            unchanged(
                ErrorCode::PreconditionFailed,
                "the saved Cloudflare link of this domain requires review; the server administrator reconnects it",
                "link_invalid",
            )
        })?;
    let account_id = link.get("accountId").and_then(Value::as_str);
    let token = file
        .get("accounts")
        .and_then(Value::as_array)
        .and_then(|a| {
            a.iter()
                .find(|acc| acc.get("id").and_then(Value::as_str) == account_id)
        })
        .ok_or_else(not_linked)?
        .get("token")
        .and_then(Value::as_str)
        .filter(|t| is_token(t))
        .ok_or_else(|| {
            unchanged(
                ErrorCode::PreconditionFailed,
                "the Cloudflare account of this domain has no stored API token; the server administrator reconnects it",
                "token_unavailable",
            )
        })?;
    Ok((zone_id.to_owned(), token.to_owned()))
}

/// The curl config of one purge; it carries the token, so it only ever goes on stdin.
pub fn purge_config(zone_id: &str, token: &str, address: std::net::IpAddr) -> Result<String> {
    let url = format!("{API}/zones/{zone_id}/purge_cache");
    let (host, port) = https_target(&url).ok_or_else(|| {
        xpanel_err(
            ErrorCode::ServiceUnavailable,
            "the Cloudflare API address is invalid",
        )
    })?;
    let headers = [
        ("Authorization".to_owned(), format!("Bearer {token}")),
        ("Content-Type".to_owned(), "application/json".to_owned()),
        ("Accept".to_owned(), "application/json".to_owned()),
    ];
    let req = HttpsRequest {
        method: "POST",
        url: &url,
        headers: &headers,
        body: Some(r#"{"purge_everything":true}"#),
    };
    Ok(curl_config(&req, &host, port, address))
}

pub(crate) fn unrecognized() -> xpanel_core::XpanelError {
    unchanged(
        ErrorCode::ServiceUnavailable,
        "Cloudflare returned an unrecognized response",
        "provider_response_invalid",
    )
}

/// Reads Cloudflare's `{success, errors, result}` envelope; `unreadable` answers an answer that is not one.
fn envelope(
    status: u16,
    body: &str,
    unreadable: fn() -> xpanel_core::XpanelError,
) -> Result<Value> {
    let parsed: Option<Value> = (body.len() <= 1024 * 1024)
        .then(|| serde_json::from_str(body).ok())
        .flatten();
    let Some(envelope) = parsed.filter(|v| v.get("success").is_some_and(Value::is_boolean)) else {
        return Err(unreadable());
    };
    if envelope["success"] != json!(true) || !(200..300).contains(&status) {
        let codes: Vec<i64> = envelope
            .get("errors")
            .and_then(Value::as_array)
            .map(|e| {
                e.iter()
                    .take(5)
                    .map(|i| i.get("code").and_then(Value::as_i64).unwrap_or(0))
                    .collect()
            })
            .unwrap_or_default();
        return Err(xpanel_err_detail(
            if matches!(status, 401 | 403) {
                ErrorCode::Forbidden
            } else {
                ErrorCode::PreconditionFailed
            },
            "Cloudflare refused the request",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("provider_refused")),
                ("providerStatus", json!(status)),
                ("providerCodes", json!(codes)),
            ],
        ));
    }
    Ok(envelope.get("result").cloned().unwrap_or(Value::Null))
}

/// Reads the envelope of one purge.
pub fn purge_outcome(status: u16, body: &str, zone_id: &str, domain: &str) -> Result<Value> {
    let result = envelope(status, body, unknown_outcome)?;
    // Cloudflare answers with the zone id once the purge is accepted; there is no cache state to read back.
    if result.get("id").and_then(Value::as_str) != Some(zone_id) {
        return Err(unknown_outcome());
    }
    Ok(json!({ "domain": domain, "outcome": "accepted", "observedAt": now_iso_utc() }))
}

/// `POST /api/account/sec/cloudflare/purge`: purges the whole cache of the domain's zone.
pub async fn purge(
    executor: &LinuxHostExecutor,
    root: &Path,
    owned: &[String],
    domain: &str,
) -> Result<Value> {
    let (zone_id, token) = linked_zone(root, owned, domain)?;
    let (host, port) = https_target(API).ok_or_else(|| {
        xpanel_err(
            ErrorCode::ServiceUnavailable,
            "the Cloudflare API address is invalid",
        )
    })?;
    let address = public_address(&host, port).await.map_err(|_| {
        unchanged(
            ErrorCode::ServiceUnavailable,
            "Cloudflare could not be reached",
            "provider_unreachable",
        )
    })?;
    let config = purge_config(&zone_id, &token, address)?;
    let argv = ["/usr/bin/curl", "-q", "--config", "-"].map(str::to_owned);
    let res = executor
        .run_command_input(&argv, None, Some(config.as_bytes()))
        .await
        .map_err(|_| unknown_outcome())?;
    let status = res
        .stderr
        .lines()
        .find_map(|l| l.strip_prefix("xpanel-status="))
        .and_then(|s| s.trim().parse::<u16>().ok())
        .filter(|s| *s > 0)
        .ok_or_else(unknown_outcome)?;
    purge_outcome(status, &res.stdout, &zone_id, domain)
}

/// Record types compared with the server's zone; NS and SOA belong to the provider.
const COMPARED: [&str; 7] = ["A", "AAAA", "CNAME", "MX", "TXT", "CAA", "SRV"];
const MAX_RECORDS: usize = 500;
const RECORD_PAGES: u32 = 5;

/// One record of either side: name, type, content and priority.
pub struct ZoneEntry<'a> {
    pub name: &'a str,
    pub kind: &'a str,
    pub content: &'a str,
    pub priority: Option<i64>,
    pub proxied: Option<bool>,
}

fn clean(kind: &str, content: &str) -> String {
    let value = if kind == "TXT"
        && content.len() >= 2
        && content.starts_with('"')
        && content.ends_with('"')
    {
        &content[1..content.len() - 1]
    } else {
        content
    };
    if matches!(kind, "CNAME" | "MX" | "NS") {
        value.trim_end_matches('.').to_ascii_lowercase()
    } else {
        value.to_owned()
    }
}

/// Compares the server's saved records with the Cloudflare zone by name, type and content.
/// A proxied (orange-cloud) record is published with Cloudflare's own addresses: only its presence counts.
pub fn compare_records(zone: &str, local: &[ZoneEntry], remote: &[ZoneEntry]) -> Vec<Value> {
    struct Group {
        local: Vec<String>,
        remote: Vec<String>,
        proxied: Option<bool>,
    }
    let fqdn = |name: &str| -> String {
        let name = name.to_ascii_lowercase();
        if name == "@" {
            zone.to_owned()
        } else if name == zone || name.ends_with(&format!(".{zone}")) {
            name
        } else {
            format!("{name}.{zone}")
        }
    };
    let value = |e: &ZoneEntry| match e.priority {
        Some(p) => format!("{p} {}", clean(e.kind, e.content)),
        None => clean(e.kind, e.content),
    };
    let mut groups: std::collections::BTreeMap<(String, String), Group> = Default::default();
    for (side, entries) in [(0, local), (1, remote)] {
        for e in entries.iter().filter(|e| COMPARED.contains(&e.kind)) {
            let g = groups
                .entry((fqdn(e.name), e.kind.to_owned()))
                .or_insert(Group {
                    local: Vec::new(),
                    remote: Vec::new(),
                    proxied: None,
                });
            if side == 0 {
                g.local.push(value(e));
            } else {
                g.remote.push(value(e));
                g.proxied = Some(g.proxied == Some(true) || e.proxied == Some(true));
            }
        }
    }
    groups
        .into_iter()
        .take(MAX_RECORDS)
        .map(|((name, kind), mut g)| {
            g.local.sort();
            g.remote.sort();
            let state = if g.remote.is_empty() {
                "missing_at_cloudflare"
            } else if g.local.is_empty() {
                "only_at_cloudflare"
            } else if g.proxied == Some(true) || g.local == g.remote {
                "match"
            } else {
                "differs"
            };
            json!({ "name": name, "type": kind, "local": g.local, "cloudflare": g.remote, "proxied": g.proxied, "state": state })
        })
        .collect()
}

/// The zone detail from Cloudflare's zone, SSL setting and record pages; any unexpected shape is refused.
pub fn zone_view(
    domain: &str,
    zone_id: &str,
    zone: &Value,
    ssl: &Value,
    pages: &[Value],
    local: Option<&[crate::ports::DnsRecordEntry]>,
) -> Result<Value> {
    let status = zone.get("status").and_then(Value::as_str).filter(|s| {
        (1..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
    });
    let ssl_mode = ssl
        .get("value")
        .and_then(Value::as_str)
        .filter(|m| matches!(*m, "off" | "flexible" | "full" | "strict"));
    let (Some(status), Some(ssl_mode), Some(servers), true, true) = (
        status,
        ssl_mode,
        zone.get("name_servers").and_then(Value::as_array),
        zone.get("id").and_then(Value::as_str) == Some(zone_id),
        zone.get("name").and_then(Value::as_str) == Some(domain),
    ) else {
        return Err(unrecognized());
    };
    let name_servers: Vec<&str> = servers
        .iter()
        .filter_map(Value::as_str)
        .filter(|n| {
            (1..=253).contains(&n.len())
                && n.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
        })
        .take(8)
        .collect();
    let mut remote = Vec::new();
    for page in pages {
        let rows = page.as_array().ok_or_else(unrecognized)?;
        for row in rows {
            let (Some(name), Some(kind), Some(content)) = (
                row.get("name").and_then(Value::as_str),
                row.get("type").and_then(Value::as_str),
                row.get("content")
                    .and_then(Value::as_str)
                    .filter(|c| c.len() <= 4096),
            ) else {
                continue;
            };
            remote.push(ZoneEntry {
                name,
                kind,
                content,
                priority: row.get("priority").and_then(Value::as_i64),
                proxied: row.get("proxied").and_then(Value::as_bool),
            });
        }
    }
    let truncated = pages.len() == RECORD_PAGES as usize
        && pages
            .last()
            .and_then(Value::as_array)
            .is_some_and(|r| r.len() >= 100);
    let local_entries: Vec<ZoneEntry> = local
        .unwrap_or(&[])
        .iter()
        .map(|r| ZoneEntry {
            name: &r.name,
            kind: &r.record_type,
            content: &r.content,
            priority: r.priority.map(i64::from),
            proxied: None,
        })
        .collect();
    Ok(json!({
        "domain": domain,
        "zoneId": zone_id,
        "status": status,
        "paused": zone.get("paused") == Some(&Value::Bool(true)),
        "nameServers": name_servers,
        "sslMode": ssl_mode,
        "localZone": local.is_some(),
        "records": compare_records(domain, &local_entries, &remote),
        "truncated": truncated,
        "observedAt": now_iso_utc(),
    }))
}

/// One read of the v4 API with the token on stdin.
async fn api_get(
    executor: &LinuxHostExecutor,
    address: std::net::IpAddr,
    token: &str,
    path: &str,
) -> Result<Value> {
    api_call(executor, address, token, "GET", path, None).await
}

/// The address of the API that its calls connect to.
pub(crate) async fn address() -> Result<std::net::IpAddr> {
    let (host, port) = https_target(API).ok_or_else(unrecognized)?;
    public_address(&host, port).await.map_err(|_| {
        unchanged(
            ErrorCode::ServiceUnavailable,
            "Cloudflare could not be reached",
            "provider_unreachable",
        )
    })
}

/// One v4 API call, with `body` as JSON.
pub(crate) async fn api_call(
    executor: &LinuxHostExecutor,
    address: std::net::IpAddr,
    token: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> Result<Value> {
    let (status, text) = api_text(executor, address, token, method, path, body).await?;
    envelope(status, &text, unrecognized)
}

/// The status and the text of one call; its GraphQL answers come without the envelope.
pub(crate) async fn api_text(
    executor: &LinuxHostExecutor,
    address: std::net::IpAddr,
    token: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> Result<(u16, String)> {
    let url = format!("{API}{path}");
    let (host, port) = https_target(&url).ok_or_else(unrecognized)?;
    let mut headers = vec![
        ("Authorization".to_owned(), format!("Bearer {token}")),
        ("Accept".to_owned(), "application/json".to_owned()),
    ];
    if body.is_some() {
        headers.push(("Content-Type".to_owned(), "application/json".to_owned()));
    }
    let req = HttpsRequest {
        method,
        url: &url,
        headers: &headers,
        body,
    };
    let config = curl_config(&req, &host, port, address);
    let argv = ["/usr/bin/curl", "-q", "--config", "-"].map(str::to_owned);
    let unreachable = || {
        unchanged(
            ErrorCode::ServiceUnavailable,
            "Cloudflare could not be reached",
            "provider_unreachable",
        )
    };
    let res = executor
        .run_command_input(&argv, None, Some(config.as_bytes()))
        .await
        .map_err(|_| unreachable())?;
    let status = res
        .stderr
        .lines()
        .find_map(|l| l.strip_prefix("xpanel-status="))
        .and_then(|s| s.trim().parse::<u16>().ok())
        .filter(|s| *s > 0)
        .ok_or_else(unreachable)?;
    Ok((status, res.stdout))
}

/// `GET /api/account/sec/cloudflare/zone?domain=`: the linked zone's state and its records beside the server's.
pub async fn zone(
    executor: &LinuxHostExecutor,
    root: &Path,
    owned: &[String],
    domain: &str,
    local: Option<&[crate::ports::DnsRecordEntry]>,
) -> Result<Value> {
    let (zone_id, token) = linked_zone(root, owned, domain)?;
    let address = address().await?;
    let zone = api_get(executor, address, &token, &format!("/zones/{zone_id}")).await?;
    let ssl = api_get(
        executor,
        address,
        &token,
        &format!("/zones/{zone_id}/settings/ssl"),
    )
    .await?;
    let mut pages = Vec::new();
    for page in 1..=RECORD_PAGES {
        let rows = api_get(
            executor,
            address,
            &token,
            &format!("/zones/{zone_id}/dns_records?per_page=100&page={page}"),
        )
        .await?;
        let full = rows.as_array().is_some_and(|r| r.len() >= 100);
        pages.push(rows);
        if !full {
            break;
        }
    }
    zone_view(domain, &zone_id, &zone, &ssl, &pages, local)
}

/// The link whose zone holds `domain`: the longest linked name equal to it or a parent of it. An
/// account writes only into a zone of its own domains; a neighbour's zone would be a takeover.
fn site_link<'a>(file: &'a Value, owned: &[String], domain: &str, root: bool) -> Option<&'a Value> {
    file.get("links")?
        .as_array()?
        .iter()
        .filter_map(|l| Some((l, l.get("domain")?.as_str()?)))
        .filter(|(_, name)| domain == *name || domain.ends_with(&format!(".{name}")))
        .filter(|(_, name)| root || owned.iter().any(|d| d == name))
        .max_by_key(|(_, name)| name.len())
        .map(|(l, _)| l)
}

/// The ids of the zones in a `/zones?name=` answer named exactly `domain`.
pub(crate) fn zone_ids_named(zones: &Value, domain: &str) -> Vec<String> {
    zones
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter(|z| z["name"] == domain)
                .filter_map(|z| z["id"].as_str())
                .filter(|id| {
                    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                })
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// The A record of a site created with "add a record automatically": in the Cloudflare zone that
/// holds the name, to the public address the site is served from. Why nothing was written is
/// reported, never raised: the site itself already exists.
pub async fn publish_site_record(
    executor: &LinuxHostExecutor,
    root: &Path,
    policy: &Value,
    owned: &[String],
    domain: &str,
    ipv4: Option<&str>,
    is_root: bool,
) -> Value {
    let skipped = |reason: &str| json!({ "state": "skipped", "reason": reason });
    if policy.get("enabled") != Some(&json!(true)) {
        return skipped("auto_dns_disabled");
    }
    let Some(ip) = ipv4.filter(|ip| {
        ip.parse::<std::net::Ipv4Addr>()
            .is_ok_and(|a| xpanel_os::validate::is_public_address(&std::net::IpAddr::V4(a)))
    }) else {
        return skipped("server_ip_not_public");
    };
    let Ok(file) = providers(root) else {
        return json!({ "state": "failed", "reason": "provider_file_unreadable" });
    };
    let is_zone_id =
        |z: &str| z.len() == 32 && z.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    let linked = match site_link(&file, owned, domain, is_root) {
        Some(link) => {
            let zone_id = link
                .get("zoneId")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let token = file
                .get("accounts")
                .and_then(Value::as_array)
                .and_then(|a| a.iter().find(|acc| acc.get("id") == link.get("accountId")))
                .and_then(|acc| acc.get("token").and_then(Value::as_str))
                .filter(|t| is_token(t));
            match (is_zone_id(zone_id), token) {
                (true, Some(token)) => Some((zone_id.to_owned(), token.to_owned())),
                _ => return json!({ "state": "failed", "reason": "link_invalid" }),
            }
        }
        // Root may publish into any zone of the server's Cloudflare accounts that is named
        // exactly as the site; an account owner only into its own linked domains.
        None if is_root => None,
        None => return skipped("no_provider_zone"),
    };
    let result = async {
        let (host, port) = https_target(API).ok_or_else(unrecognized)?;
        let address = public_address(&host, port)
            .await
            .map_err(|_| unrecognized())?;
        let (zone_id, token) = match linked {
            Some(found) => found,
            None => {
                let tokens = file
                    .get("accounts")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|acc| acc.get("token").and_then(Value::as_str))
                            .filter(|t| is_token(t))
                            .map(str::to_owned)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let mut found = None;
                for token in tokens {
                    let Ok(zones) = api_get(
                        executor,
                        address,
                        &token,
                        &format!("/zones?name={domain}&per_page=5"),
                    )
                    .await
                    else {
                        continue;
                    };
                    let ids = zone_ids_named(&zones, domain);
                    if let [id] = ids.as_slice() {
                        found = Some((id.clone(), token));
                        break;
                    }
                }
                match found {
                    Some(f) => f,
                    None => return Ok(skipped("no_provider_zone")),
                }
            }
        };
        let token = token.as_str();
        let found = api_get(
            executor,
            address,
            token,
            &format!("/zones/{zone_id}/dns_records?type=A&name={domain}"),
        )
        .await?;
        let rows = found.as_array().ok_or_else(unrecognized)?;
        let contents: Vec<&str> = rows.iter().filter_map(|r| r["content"].as_str()).collect();
        if contents.contains(&ip) {
            return Ok(json!({ "state": "exists", "name": domain, "address": ip }));
        }
        if !rows.is_empty() {
            return Ok(skipped("record_differs"));
        }
        let record = json!({
            "type": "A",
            "name": domain,
            "content": ip,
            "ttl": policy.get("ttl").and_then(Value::as_u64).unwrap_or(3600),
            "proxied": policy.get("proxied") == Some(&json!(true)),
        });
        api_call(
            executor,
            address,
            token,
            "POST",
            &format!("/zones/{zone_id}/dns_records"),
            Some(&record.to_string()),
        )
        .await?;
        Ok::<_, xpanel_core::XpanelError>(
            json!({ "state": "created", "name": domain, "address": ip }),
        )
    }
    .await;
    result.unwrap_or_else(|e| {
        let reason = e.detail.get("reason").and_then(Value::as_str).map_or_else(
            || format!("{:?}", e.code).to_ascii_lowercase(),
            str::to_owned,
        );
        json!({ "state": "failed", "reason": reason })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_site_record_goes_only_into_the_closest_own_zone() {
        let file = json!({ "links": [
            { "domain": "example.com", "zoneId": "a" },
            { "domain": "shop.example.com", "zoneId": "b" },
            { "domain": "other.net", "zoneId": "c" },
        ]});
        let owned = vec!["example.com".to_owned(), "shop.example.com".to_owned()];
        let pick =
            |d: &str, root: bool| site_link(&file, &owned, d, root).map(|l| l["zoneId"].clone());
        assert_eq!(pick("blog.shop.example.com", false), Some(json!("b")));
        assert_eq!(pick("example.com", false), Some(json!("a")));
        assert_eq!(pick("x.other.net", false), None);
        assert_eq!(pick("x.other.net", true), Some(json!("c")));
        assert_eq!(pick("notexample.com", true), None);
    }

    #[test]
    fn root_fallback_takes_only_a_zone_named_exactly_as_the_site() {
        let zones = json!([
            { "id": "0123456789abcdef0123456789abcdef", "name": "site.example" },
            { "id": "fedcba9876543210fedcba9876543210", "name": "other.example" },
            { "id": "not-an-id", "name": "site.example" },
        ]);
        assert_eq!(
            zone_ids_named(&zones, "site.example"),
            vec!["0123456789abcdef0123456789abcdef".to_owned()]
        );
        assert!(zone_ids_named(&zones, "www.site.example").is_empty());
        assert!(zone_ids_named(&json!({ "id": "x" }), "site.example").is_empty());
    }

    const ZONE: &str = "0123456789abcdef0123456789abcdef";
    const TOKEN: &str = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJ-_12";

    fn root_with(file: Value) -> crate::test_dir::TestDir {
        let dir = crate::test_dir::TestDir::new("xpanel-cloudflare");
        let path = dir.join(PROVIDERS_FILE);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, file.to_string()).unwrap();
        dir
    }

    fn owned() -> Vec<String> {
        vec!["b.example".to_owned(), "a.example".to_owned()]
    }

    #[test]
    fn zone_view_compares_the_server_records_with_the_cloudflare_zone() {
        let local: Vec<crate::ports::DnsRecordEntry> = serde_json::from_value(json!([
            { "name": "@", "type": "A", "content": "192.0.2.1", "ttl": 300 },
            { "name": "www", "type": "CNAME", "content": "A.Example.", "ttl": 300 },
            { "name": "@", "type": "MX", "content": "mail.a.example.", "ttl": 300, "priority": 10 },
            { "name": "@", "type": "TXT", "content": "\"v=spf1 -all\"", "ttl": 300 },
            { "name": "@", "type": "NS", "content": "ns1.a.example", "ttl": 300 },
        ]))
        .unwrap();
        let zone = json!({ "id": ZONE, "name": "a.example", "status": "active", "paused": false, "name_servers": ["ns1.cloudflare.com", "BAD SERVER"] });
        let ssl = json!({ "id": "ssl", "value": "strict" });
        let rows = json!([
            { "name": "a.example", "type": "A", "content": "104.16.0.1", "proxied": true },
            { "name": "www.a.example", "type": "CNAME", "content": "a.example", "proxied": false },
            { "name": "a.example", "type": "MX", "content": "mx.other.example", "priority": 10 },
            { "name": "a.example", "type": "TXT", "content": "v=spf1 -all" },
            { "name": "x.a.example", "type": "AAAA", "content": "2001:db8::1" },
        ]);
        let view = zone_view("a.example", ZONE, &zone, &ssl, &[rows], Some(&local)).unwrap();
        assert_eq!(view["sslMode"], "strict");
        assert_eq!(view["nameServers"], json!(["ns1.cloudflare.com"]));
        assert_eq!(view["localZone"], true);
        assert_eq!(view["truncated"], false);
        let state = |name: &str, kind: &str| {
            view["records"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["name"] == name && r["type"] == kind)
                .map(|r| r["state"].as_str().unwrap().to_owned())
        };
        assert_eq!(state("a.example", "A").as_deref(), Some("match"));
        assert_eq!(state("www.a.example", "CNAME").as_deref(), Some("match"));
        assert_eq!(state("a.example", "MX").as_deref(), Some("differs"));
        assert_eq!(state("a.example", "TXT").as_deref(), Some("match"));
        assert_eq!(
            state("x.a.example", "AAAA").as_deref(),
            Some("only_at_cloudflare")
        );
        assert_eq!(state("a.example", "NS"), None);
        // A zone answer for another zone is refused, never shown.
        let other =
            json!({ "id": ZONE, "name": "b.example", "status": "active", "name_servers": [] });
        assert!(zone_view("a.example", ZONE, &other, &ssl, &[], None).is_err());
        let none = zone_view("a.example", ZONE, &zone, &ssl, &[json!([])], None).unwrap();
        assert_eq!(none["localZone"], false);
    }

    #[test]
    fn lists_owned_domains_with_their_links_and_never_the_token() {
        let dir = root_with(json!({
            "accounts": [{ "id": "c1", "token": TOKEN }],
            "links": [{ "domain": "b.example", "accountId": "c1", "zoneId": ZONE }, { "domain": "other.example", "accountId": "c1", "zoneId": ZONE }],
        }));
        let view = domains(&dir, &owned()).unwrap();
        assert_eq!(
            view,
            json!({ "domains": [
                { "domain": "a.example", "linked": false, "zoneId": null },
                { "domain": "b.example", "linked": true, "zoneId": ZONE },
            ] })
        );
        assert!(!view.to_string().contains(TOKEN));
    }

    #[test]
    fn purge_needs_an_owned_linked_domain_with_a_stored_token() {
        let dir = root_with(json!({
            "accounts": [{ "id": "c1", "token": TOKEN }, { "id": "c2", "tokenId": "cf_x" }],
            "links": [
                { "domain": "a.example", "accountId": "c1", "zoneId": ZONE },
                { "domain": "b.example", "accountId": "c2", "zoneId": ZONE },
            ],
        }));
        assert_eq!(
            linked_zone(&dir, &owned(), "a.example").unwrap(),
            (ZONE.to_owned(), TOKEN.to_owned())
        );
        let code = |d: &str| linked_zone(&dir, &owned(), d).unwrap_err();
        assert_eq!(code("other.example").code, ErrorCode::NotFound);
        let e = code("b.example");
        assert_eq!(e.code, ErrorCode::PreconditionFailed);
        assert_eq!(e.detail["reason"], json!("token_unavailable"));
        let dir = root_with(json!({ "accounts": [], "links": [] }));
        let e = linked_zone(&dir, &owned(), "a.example").unwrap_err();
        assert_eq!(e.detail["reason"], json!("not_linked"));
    }

    #[test]
    fn the_token_travels_only_in_the_stdin_config_of_the_pinned_purge() {
        let config = purge_config(ZONE, TOKEN, "104.16.0.1".parse().unwrap()).unwrap();
        assert!(config.contains(&format!(
            "url = \"https://api.cloudflare.com/client/v4/zones/{ZONE}/purge_cache\""
        )));
        assert!(config.contains("resolve = \"api.cloudflare.com:443:104.16.0.1\""));
        assert!(config.contains(&format!("header = \"Authorization: Bearer {TOKEN}\"")));
        assert!(config.contains("data-binary = \"{\\\"purge_everything\\\":true}\""));
        assert!(config.contains("request = \"POST\""));
    }

    #[test]
    fn only_the_zone_id_echo_counts_as_an_accepted_purge() {
        let ok = format!(r#"{{"success":true,"errors":[],"result":{{"id":"{ZONE}"}}}}"#);
        let v = purge_outcome(200, &ok, ZONE, "a.example").unwrap();
        assert_eq!(v["outcome"], json!("accepted"));
        assert_eq!(v["domain"], json!("a.example"));
        let refused = r#"{"success":false,"errors":[{"code":10000}],"result":null}"#;
        let e = purge_outcome(403, refused, ZONE, "a.example").unwrap_err();
        assert_eq!(e.code, ErrorCode::Forbidden);
        assert_eq!(e.detail["providerCodes"], json!([10000]));
        for unknown in [
            "",
            "not json",
            r#"{"success":true,"result":{"id":"other"}}"#,
        ] {
            let e = purge_outcome(200, unknown, ZONE, "a.example").unwrap_err();
            assert_eq!(e.detail["unknownOutcome"], json!(true), "{unknown}");
        }
    }
}
