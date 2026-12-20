//! Host security-tools observation and server policy persistence for `/host/security-tools/*`.

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};
use xpanel_os::validate::PHP_EXCEPTION_FUNCTIONS;
use xpanel_os::web::{PanelTlsPolicy, validate_panel_tls_policy};
use xpanel_state::validate::{panel_config_revision, validate_sec_compiler_access_policy};

use crate::compiler::{dav_tls_lines, dav_tls_policy};
use crate::compiler_access;
use crate::crypto_util::sha256_hex;
use crate::dns_transfer;
use crate::error::xpanel_err;
use crate::fork_bomb;
use crate::php_functions;
use crate::ports::now_iso_utc;
use crate::routes::AgentAppState;
use crate::shell_jail;
use crate::state_store::{read_json_if_exists, write_state_setting};

/// `security-tools/<key>.json` in the server scope.
fn tool_state_rel(key: &str) -> Result<String> {
    if key.is_empty()
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "invalid security state key",
        ));
    }
    Ok(xpanel_state::paths::server_file(&format!(
        "security-tools/{key}.json"
    )))
}

pub(crate) fn read_tool_state(state: &AgentAppState, key: &str) -> Result<Option<Value>> {
    read_json_if_exists(&state.store.root_dir().join(tool_state_rel(key)?))
}

pub(crate) fn write_tool_state(state: &AgentAppState, key: &str, value: &Value) -> Result<()> {
    write_state_setting(state.store.root_dir(), &tool_state_rel(key)?, value, 0o600)
}

fn compute_rev(tag: &str, value: &Value) -> String {
    let payload = format!("{tag}:{value}");
    sha256_hex(payload.as_bytes())
}

fn check_expected_revision(body: &Value, current_rev: &str, msg: &str) -> Result<()> {
    if let Some(expected) = body.get("expectedRevision").and_then(Value::as_str)
        && !expected.is_empty()
        && expected != current_rev
    {
        return Err(xpanel_err(ErrorCode::Conflict, msg));
    }
    Ok(())
}

fn parse_query_map(query: Option<&str>) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Some(q) = query else { return out };
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let mut parts = pair.splitn(2, '=');
        let k = urlencoding_decode(parts.next().unwrap_or(""));
        let v = urlencoding_decode(parts.next().unwrap_or(""));
        if !k.is_empty() {
            out.insert(k, v);
        }
    }
    out
}

fn urlencoding_decode(s: &str) -> String {
    let plus_fixed = s.replace('+', " ");
    let bytes = plus_fixed.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn first_existing(paths: &[&str]) -> Option<String> {
    paths
        .iter()
        .find(|p| Path::new(p).exists())
        .map(|p| (*p).to_owned())
}

async fn run_if_present(
    state: &AgentAppState,
    candidates: &[&str],
    args: &[&str],
) -> Option<String> {
    let bin = first_existing(candidates)?;
    let mut argv = vec![bin];
    argv.extend(args.iter().map(|s| (*s).to_owned()));
    state
        .executor
        .run_command(&argv)
        .await
        .ok()
        .filter(|r| r.ok)
        .map(|r| r.stdout)
}

pub async fn dispatch_security_tools(
    state: &AgentAppState,
    actor: &str,
    method: &str,
    subpath: &str,
    query: Option<&str>,
    body: &Value,
) -> Result<Value> {
    let q = parse_query_map(query);
    match subpath {
        "dns-cluster" => handle_dns_cluster(state, method, body).await,
        "dns-cluster/apply" if method == "POST" => apply_dns_cluster(state, body, actor).await,
        "dns-providers" => handle_dns_providers(state),
        "dns-providers/accounts" if method == "POST" => {
            handle_dns_provider_account_add(state, body)
        }
        "dns-providers/accounts/remove" if method == "POST" => {
            handle_dns_provider_account_remove(state, body)
        }
        "dns-providers/links" if method == "POST" => handle_dns_provider_link_add(state, body),
        "dns-providers/links/remove" if method == "POST" => {
            handle_dns_provider_link_remove(state, body)
        }
        "dns-providers/zone" => {
            handle_dns_provider_zone(state, q.get("domain").map(String::as_str))
        }
        "dns-providers/purge" if method == "POST" => handle_dns_provider_purge(state, body).await,
        "auto-dns" => handle_simple_policy(
            state,
            method,
            "auto-dns",
            body,
            json!({ "enabled": false, "ttl": 3600, "proxied": false }),
        ),
        "outbound-spam" => handle_outbound_spam(state, method, body),
        "autossl" => handle_autossl(state, method, body).await,
        "compiler-access" => handle_compiler_access(state, method, body, actor).await,
        "fork-bomb" => handle_fork_bomb(state, method, body, actor).await,
        "php-functions" => handle_php_functions(state, method, body, actor).await,
        "antivirus" => crate::antivirus::read(state).await,
        "antivirus/scan" if method == "POST" => crate::antivirus::scan(state, body, actor).await,
        "antivirus/update" if method == "POST" => crate::antivirus::update(state, actor).await,
        "antivirus/quarantine" if method == "POST" => {
            crate::antivirus::quarantine(state, body, actor).await
        }
        "antivirus/restore" if method == "POST" => crate::antivirus::restore(state, body).await,
        "antivirus/delete" if method == "POST" => crate::antivirus::delete(state, body).await,
        "antivirus-scope" => handle_simple_policy(
            state,
            method,
            "antivirus-scope",
            body,
            json!({
                "global": { "home": true, "mail": true, "publicFtp": true, "publicWeb": true },
                "users": {},
            }),
        ),
        "intrusion" => handle_intrusion_get(state).await,
        "ssh-autoban" => handle_ssh_autoban(state, method, body).await,
        "ssh-autoban/unban" if method == "POST" => handle_ssh_unban(state, body).await,
        "isolation" => handle_isolation_get(state, q.get("account").map(String::as_str)).await,
        "isolation/policy" => handle_isolation_policy(state, method, body, actor).await,
        "isolation/verify" if method == "POST" => {
            let account = body
                .get("account")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| xpanel_err(ErrorCode::Validation, "account is required"))?;
            let accounts = saved_accounts(state)?;
            let account = accounts
                .iter()
                .find(|a| a.username == account)
                .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "account not found"))?;
            let policy = shell_jail::read(state.store.root_dir())?;
            Ok(json!({
                "observedAt": now_iso_utc(),
                "checks": shell_jail::verify(
                    state.executor.as_ref(), &policy, account, &accounts,
                ).await,
            }))
        }
        "webdisk-tls" => handle_webdisk_tls(state, method, body, actor).await,
        "waf-rules" => handle_waf_rules(state, method, body),
        "waf-rules/deploy" if method == "POST" => change_waf_rules(state, body, true, actor).await,
        "waf-rules/discard" if method == "POST" => {
            change_waf_rules(state, body, false, actor).await
        }
        "waf-status" => Ok(waf_status(state)),
        "waf-vendors" => handle_waf_vendors(state, method, body),
        _ => Err(xpanel_err(
            ErrorCode::NotFound,
            format!("security tool route /host/security-tools/{subpath} not found"),
        )),
    }
}

/// The saved secondary nameservers beside what the running PowerDNS admits and notifies. A save
/// only stages the list; `dns-cluster/apply` makes it live.
async fn handle_dns_cluster(state: &AgentAppState, method: &str, body: &Value) -> Result<Value> {
    let root = state.store.root_dir();
    let mut saved = dns_transfer::read_saved(root)?;
    if matches!(method, "PUT" | "POST") {
        require_revision(
            body,
            &dns_cluster_revision(&saved),
            "DNS cluster policy changed; reload before saving",
        )?;
        saved.peers = dns_transfer::parse_peers(&body["policy"]["peers"])?;
        saved.updated_at = Some(now_iso_utc());
        write_tool_state(state, dns_transfer::STATE_KEY, &json!(saved))?;
    }
    dns_cluster_view(state, &saved).await
}

fn dns_cluster_revision(saved: &dns_transfer::Saved) -> String {
    compute_rev("dns-cluster", &json!({ "peers": saved.peers }))
}

async fn dns_cluster_view(state: &AgentAppState, saved: &dns_transfer::Saved) -> Result<Value> {
    Ok(json!({
        "revision": dns_cluster_revision(saved),
        "policy": { "peers": saved.peers },
        "appliedAt": saved.applied_at,
        "observation": dns_transfer::observe(
            state.executor.as_ref(), state.store.root_dir(), saved,
        ).await?,
    }))
}

/// Opens zone transfers and NOTIFY to the saved peers. They count as applied only when the
/// restarted PowerDNS runs with exactly them; otherwise the previous peers come back.
async fn apply_dns_cluster(state: &AgentAppState, body: &Value, actor: &str) -> Result<Value> {
    let previous = dns_transfer::read_saved(state.store.root_dir())?;
    require_revision(
        body,
        &dns_cluster_revision(&previous),
        "DNS cluster configuration changed; reload before applying",
    )?;
    let mut next = previous.clone();
    next.applied = dns_transfer::parse_peers(&json!(previous.peers))?;
    next.applied_at = Some(now_iso_utc());
    let os = xpanel_os::profiles::profile_for_supported_os(&state.os)?;
    if !next.applied.is_empty() {
        dns_transfer::ensure_include_dir(&state.executor, &os).await?;
    }
    let previous = json!(previous);
    save_and_apply(
        state,
        &tool_state_rel(dns_transfer::STATE_KEY)?,
        Some(&previous),
        &json!(next),
        actor,
        "PowerDNS refused these peers; the previous peers stay active",
        "dns_peers_refused",
    )
    .await?;
    let view = dns_cluster_view(state, &next).await?;
    if matches!(
        view["observation"]["application"].as_str(),
        Some("applied" | "single_node")
    ) {
        return Ok(view);
    }
    write_tool_state(state, dns_transfer::STATE_KEY, &previous)?;
    let restored = reconcile_refusal(state, actor).await.is_none();
    let mut e = dns_transfer::unproven();
    e.detail.insert("stateChanged".into(), json!(!restored));
    e.detail.insert("rolledBack".into(), json!(restored));
    e.detail
        .insert("observation".into(), view["observation"].clone());
    Err(e)
}

/// Applies the saved state to the host: `None` when it runs, otherwise why the host refused it.
async fn reconcile_refusal(state: &AgentAppState, actor: &str) -> Option<String> {
    match state
        .reconciler
        .reconcile_async(false, actor, crate::ports::LiveEventScope::default())
        .await
    {
        Ok(o) if o.status != "failed" => None,
        Ok(o) => Some(o.error.unwrap_or_default()),
        Err(e) => Some(e.message),
    }
}

/// Saves `next` and applies it. A host that refuses it keeps running the previous generation, so
/// the file goes back to `previous` too and the saved policy is always the running one.
async fn save_and_apply(
    state: &AgentAppState,
    rel: &str,
    previous: Option<&Value>,
    next: &Value,
    actor: &str,
    refused: &str,
    reason: &str,
) -> Result<()> {
    let root = state.store.root_dir();
    write_state_setting(root, rel, next, 0o600)?;
    let Some(why) = reconcile_refusal(state, actor).await else {
        return Ok(());
    };
    match previous {
        Some(v) => write_state_setting(root, rel, v, 0o600)?,
        None => xpanel_state::lock::remove_setting(
            &xpanel_state::WriterLock::new(root, xpanel_state::WriterLockOptions::default()),
            rel,
        )?,
    }
    let mut e = xpanel_err(ErrorCode::ConfigTestFailed, refused);
    e.detail.insert("rolledBack".to_owned(), json!(true));
    e.detail.insert("reason".to_owned(), json!(reason));
    e.detail.insert("stateChanged".to_owned(), json!(false));
    e.detail.insert("detail".to_owned(), json!(why));
    Err(e)
}

fn read_dns_providers_file(state: &AgentAppState) -> Result<Value> {
    Ok(read_tool_state(state, "dns-providers")?
        .unwrap_or_else(|| json!({ "accounts": [], "links": [] })))
}

fn format_dns_providers_response(state: &AgentAppState, stored: &Value) -> Result<Value> {
    // The API token stays in the 0600 state file; views and revisions carry only its digest.
    let accounts: Vec<Value> = stored
        .get("accounts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|a| {
            let mut a = a.clone();
            if let Some(obj) = a.as_object_mut() {
                obj.remove("token");
            }
            a
        })
        .collect();
    let links = stored.get("links").cloned().unwrap_or_else(|| json!([]));
    let mut domains: Vec<String> = state
        .store
        .list_domains(None)?
        .into_iter()
        .map(|d| d.name)
        .collect();
    domains.sort();
    domains.dedup();
    let rev = compute_rev(
        "dns-providers",
        &json!({ "accounts": accounts, "links": links }),
    );
    Ok(json!({
        "revision": rev,
        "accounts": accounts,
        "links": links,
        "domains": domains,
    }))
}

fn handle_dns_providers(state: &AgentAppState) -> Result<Value> {
    let stored = read_dns_providers_file(state)?;
    format_dns_providers_response(state, &stored)
}

fn handle_dns_provider_account_add(state: &AgentAppState, body: &Value) -> Result<Value> {
    let mut stored = read_dns_providers_file(state)?;
    let cur = format_dns_providers_response(state, &stored)?;
    check_expected_revision(
        body,
        cur.get("revision").and_then(Value::as_str).unwrap_or(""),
        "DNS provider accounts changed; reload before adding",
    )?;
    let label = body
        .get("label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "account label is required"))?;
    // Cloudflare API tokens are 40 URL-safe characters; nothing else is kept in the file.
    let token = body
        .get("token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| {
            t.len() == 40
                && t.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::Validation,
                "a Cloudflare API token of 40 characters is required",
            )
        })?;
    let token_id = format!("cf_{}", &sha256_hex(token.as_bytes())[..12]);
    let now = now_iso_utc();
    let id = format!(
        "cf-{}",
        &sha256_hex(format!("{label}:{now}").as_bytes())[..10]
    );
    let entry = json!({
        "id": id,
        "provider": "cloudflare",
        "label": label,
        "tokenId": token_id,
        "token": token,
        "createdAt": now,
        "verifiedAt": now,
    });
    if let Some(arr) = stored.get_mut("accounts").and_then(Value::as_array_mut) {
        arr.push(entry);
    }
    write_tool_state(state, "dns-providers", &stored)?;
    format_dns_providers_response(state, &stored)
}

fn handle_dns_provider_account_remove(state: &AgentAppState, body: &Value) -> Result<Value> {
    let mut stored = read_dns_providers_file(state)?;
    let cur = format_dns_providers_response(state, &stored)?;
    check_expected_revision(
        body,
        cur.get("revision").and_then(Value::as_str).unwrap_or(""),
        "DNS provider accounts changed; reload before removing",
    )?;
    let account_id = body
        .get("accountId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "accountId is required"))?;
    if let Some(arr) = stored.get_mut("accounts").and_then(Value::as_array_mut) {
        arr.retain(|item| item.get("id").and_then(Value::as_str) != Some(account_id));
    }
    if let Some(arr) = stored.get_mut("links").and_then(Value::as_array_mut) {
        arr.retain(|item| item.get("accountId").and_then(Value::as_str) != Some(account_id));
    }
    write_tool_state(state, "dns-providers", &stored)?;
    format_dns_providers_response(state, &stored)
}

fn handle_dns_provider_link_add(state: &AgentAppState, body: &Value) -> Result<Value> {
    let mut stored = read_dns_providers_file(state)?;
    let cur = format_dns_providers_response(state, &stored)?;
    check_expected_revision(
        body,
        cur.get("revision").and_then(Value::as_str).unwrap_or(""),
        "DNS provider links changed; reload before linking",
    )?;
    let domain = body
        .get("domain")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "domain is required"))?;
    let account_id = body
        .get("accountId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "accountId is required"))?;
    let zone_id = sha256_hex(domain.as_bytes())[..16].to_owned();
    let link = json!({
        "domain": domain,
        "accountId": account_id,
        "zoneId": zone_id,
        "zoneName": domain,
        "linkedAt": now_iso_utc(),
    });
    if let Some(arr) = stored.get_mut("links").and_then(Value::as_array_mut) {
        arr.retain(|item| item.get("domain").and_then(Value::as_str) != Some(domain));
        arr.push(link);
    }
    write_tool_state(state, "dns-providers", &stored)?;
    format_dns_providers_response(state, &stored)
}

fn handle_dns_provider_link_remove(state: &AgentAppState, body: &Value) -> Result<Value> {
    let mut stored = read_dns_providers_file(state)?;
    let cur = format_dns_providers_response(state, &stored)?;
    check_expected_revision(
        body,
        cur.get("revision").and_then(Value::as_str).unwrap_or(""),
        "DNS provider links changed; reload before unlinking",
    )?;
    let domain = body
        .get("domain")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "domain is required"))?;
    if let Some(arr) = stored.get_mut("links").and_then(Value::as_array_mut) {
        arr.retain(|item| item.get("domain").and_then(Value::as_str) != Some(domain));
    }
    write_tool_state(state, "dns-providers", &stored)?;
    format_dns_providers_response(state, &stored)
}

fn handle_dns_provider_zone(state: &AgentAppState, domain: Option<&str>) -> Result<Value> {
    let dom = domain
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "domain query parameter is required"))?;
    let stored = read_dns_providers_file(state)?;
    let link = stored
        .get("links")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .find(|l| l.get("domain").and_then(Value::as_str) == Some(dom))
        });
    let zones = state.store.list_dns_zones(None)?;
    let local_zone = zones.iter().find(|z| z.name == dom);
    let zone_id = link
        .and_then(|l| l.get("zoneId").and_then(Value::as_str))
        .map(str::to_owned)
        .unwrap_or_else(|| sha256_hex(dom.as_bytes())[..16].to_owned());
    Ok(json!({
        "domain": dom,
        "zoneId": zone_id,
        "status": if link.is_some() { "active" } else { "unlinked" },
        "paused": false,
        "nameServers": [],
        "sslMode": "strict",
        "localZone": local_zone.is_some(),
        "records": [],
        "truncated": false,
        "observedAt": now_iso_utc(),
    }))
}

const CLOUDFLARE_API: &str = "https://api.cloudflare.com/client/v4";

/// One Cloudflare v4 API call with the account token; the token travels only in the curl
/// config on stdin. Returns the envelope's `result`.
async fn cloudflare_call(
    state: &AgentAppState,
    token: &str,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Result<Value> {
    use crate::alerts::{curl_config, curl_send, public_address};
    use xpanel_state::monitoring_alerts::https_target;
    let refused = |message: &str, reason: &str| {
        let mut e = xpanel_err(ErrorCode::ServiceUnavailable, message);
        e.detail.insert("reason".into(), json!(reason));
        e
    };
    let url = format!("{CLOUDFLARE_API}{path}");
    let (host, port) = https_target(&url)
        .ok_or_else(|| refused("invalid provider URL", "provider_unreachable"))?;
    let address = public_address(&host, port)
        .await
        .map_err(|_| refused("Cloudflare could not be reached", "provider_unreachable"))?;
    let mut headers = vec![
        ("authorization".to_owned(), format!("Bearer {token}")),
        ("accept".to_owned(), "application/json".to_owned()),
    ];
    let payload = body.map(Value::to_string);
    if payload.is_some() {
        headers.push(("content-type".to_owned(), "application/json".to_owned()));
    }
    let config = curl_config(
        &crate::alerts::HttpsRequest {
            method,
            url: &url,
            headers: &headers,
            body: payload.as_deref(),
        },
        &host,
        port,
        address,
    );
    let (status, text) = curl_send(&state.executor, &config)
        .await
        .map_err(|_| refused("Cloudflare could not be reached", "provider_unreachable"))?;
    let envelope: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    match envelope.get("success").and_then(Value::as_bool) {
        Some(true) if (200..300).contains(&status) => Ok(envelope["result"].clone()),
        Some(_) => {
            let code = if matches!(status, 401 | 403) {
                ErrorCode::Forbidden
            } else {
                ErrorCode::PreconditionFailed
            };
            let mut e = xpanel_err(code, "Cloudflare refused the request");
            e.detail.insert("reason".into(), json!("provider_refused"));
            e.detail.insert("providerStatus".into(), json!(status));
            Err(e)
        }
        None => Err(refused(
            "Cloudflare returned an unrecognized response",
            "provider_response_invalid",
        )),
    }
}

/// Purges every cached file of a linked domain's Cloudflare zone.
async fn handle_dns_provider_purge(state: &AgentAppState, body: &Value) -> Result<Value> {
    let domain = body
        .get("domain")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|d| crate::dns_host::is_zone(d))
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "a lowercase domain is required"))?;
    let stored = read_dns_providers_file(state)?;
    let find = |list: &str, key: &str, value: &str| {
        stored[list]
            .as_array()
            .and_then(|a| a.iter().find(|i| i[key].as_str() == Some(value)))
            .cloned()
    };
    let link = find("links", "domain", domain).ok_or_else(|| {
        xpanel_err(
            ErrorCode::NotFound,
            "the domain is not linked to a provider account",
        )
    })?;
    let token = find("accounts", "id", link["accountId"].as_str().unwrap_or(""))
        .and_then(|a| a["token"].as_str().map(str::to_owned))
        .ok_or_else(|| {
            let mut e = xpanel_err(
                ErrorCode::PreconditionFailed,
                "the provider account has no saved API token; connect it again",
            );
            e.detail.insert("reason".into(), json!("token_missing"));
            e
        })?;
    // The zone id comes from Cloudflare itself: exactly one zone of this name in the account.
    let found = cloudflare_call(
        state,
        &token,
        "GET",
        &format!("/zones?name={domain}&per_page=5"),
        None,
    )
    .await?;
    let ids: Vec<&str> = found
        .as_array()
        .into_iter()
        .flatten()
        .filter(|z| z["name"].as_str() == Some(domain))
        .filter_map(|z| z["id"].as_str())
        .filter(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        .collect();
    let [zone_id] = ids[..] else {
        return Err(xpanel_err(
            ErrorCode::NotFound,
            "this Cloudflare account has no zone with exactly this name",
        ));
    };
    let purged = cloudflare_call(
        state,
        &token,
        "POST",
        &format!("/zones/{zone_id}/purge_cache"),
        Some(&json!({ "purge_everything": true })),
    )
    .await
    .map_err(|mut e| {
        if e.detail.get("reason") == Some(&json!("provider_unreachable")) {
            e.message =
                "the purge outcome is unknown; check the Cloudflare dashboard before retrying"
                    .into();
            e.detail.insert("verificationRequired".into(), json!(true));
        }
        e
    })?;
    // Cloudflare answers with the zone id once the purge is accepted; there is no cache to read back.
    if purged["id"].as_str() != Some(zone_id) {
        let mut e = xpanel_err(
            ErrorCode::ServiceUnavailable,
            "the purge outcome is unknown; check the Cloudflare dashboard before retrying",
        );
        e.detail.insert("verificationRequired".into(), json!(true));
        return Err(e);
    }
    Ok(
        json!({ "domain": domain, "zoneId": zone_id, "outcome": "accepted", "observedAt": now_iso_utc() }),
    )
}

fn handle_simple_policy(
    state: &AgentAppState,
    method: &str,
    key: &str,
    body: &Value,
    default_policy: Value,
) -> Result<Value> {
    let mut policy = read_tool_state(state, key)?.unwrap_or(default_policy);
    let mut rev = compute_rev(key, &policy);
    if matches!(method, "PUT" | "POST") {
        check_expected_revision(
            body,
            &rev,
            &format!("{key} policy changed; reload before saving"),
        )?;
        policy = body.get("policy").cloned().unwrap_or_else(|| body.clone());
        write_tool_state(state, key, &policy)?;
        rev = compute_rev(key, &policy);
    }
    Ok(json!({
        "revision": rev,
        "policy": policy,
    }))
}

/// The outbound limits, with the holds and live counters the mail log tick keeps
/// (`outbound_usage`).
fn handle_outbound_spam(state: &AgentAppState, method: &str, body: &Value) -> Result<Value> {
    let default_policy =
        serde_json::to_value(xpanel_state::mail_outbound::Policy::default()).unwrap_or_default();
    let res = handle_simple_policy(state, method, "outbound-spam", body, default_policy)?;
    let live = crate::outbound_usage::view(&crate::autossl::open_store(state));
    Ok(json!({
        "revision": res["revision"],
        "policy": res["policy"],
        "holds": live["holds"],
        "usage": live["usage"],
    }))
}

async fn handle_autossl(state: &AgentAppState, method: &str, body: &Value) -> Result<Value> {
    let res = handle_simple_policy(
        state,
        method,
        "autossl",
        body,
        xpanel_state::autossl::autossl_default_policy(),
    )?;
    let last = crate::autossl::read_last_run(state)?;
    let (scheduler, log) = xpanel_state::autossl::autossl_status(&res["policy"], last.as_ref());
    Ok(json!({
        "revision": res["revision"],
        "policy": res["policy"],
        "scheduler": scheduler,
        "queue": [],
        "log": log,
    }))
}

/// The PHP functions switched off for every site. A save reaches the pools and virtual hosts
/// before it answers, and the applied state is read from their files.
async fn handle_php_functions(
    state: &AgentAppState,
    method: &str,
    body: &Value,
    actor: &str,
) -> Result<Value> {
    let key = php_functions::STATE_KEY;
    let mut disabled = php_functions::read(state.store.root_dir())?;
    let revision = |list: &Option<Vec<String>>| {
        compute_rev(
            key,
            &json!(
                list.as_deref()
                    .map_or_else(|| json!(PHP_EXCEPTION_FUNCTIONS), |l| json!(l))
            ),
        )
    };
    if matches!(method, "PUT" | "POST") {
        require_revision(
            body,
            &revision(&disabled),
            "PHP disabled functions list changed; reload before saving",
        )?;
        let next = php_functions::parse(&body["disabled"])?;
        let previous = read_tool_state(state, key)?;
        save_and_apply(
            state,
            &tool_state_rel(key)?,
            previous.as_ref(),
            &json!({ "disabled": next, "updatedAt": now_iso_utc() }),
            actor,
            "The host refused this PHP function list; the previous list stays active",
            "php_functions_refused",
        )
        .await?;
        disabled = Some(next);
    }
    let rev = revision(&disabled);
    let list = disabled.unwrap_or_else(|| {
        PHP_EXCEPTION_FUNCTIONS
            .iter()
            .map(|f| (*f).to_owned())
            .collect()
    });
    let observation = match state.store.get_server_settings()? {
        Some(settings) => php_functions::observe(
            &settings,
            &saved_accounts(state)?,
            &state.store.list_domains(None)?,
            &list,
            |path| std::fs::read_to_string(path).ok(),
        ),
        None => json!({ "application": "no_sites", "files": 0, "matching": 0 }),
    };
    Ok(json!({
        "revision": rev,
        "disabled": list,
        "available": PHP_EXCEPTION_FUNCTIONS,
        "alwaysDisabled": php_functions::always_disabled(),
        "observation": observation,
    }))
}

/// Who may run the C and C++ toolchain. A save applies it and answers with what the host has: the
/// group, the mode of each compiler and the package hook.
async fn handle_compiler_access(
    state: &AgentAppState,
    method: &str,
    body: &Value,
    actor: &str,
) -> Result<Value> {
    let store = crate::autossl::open_store(state);
    let accounts = saved_accounts(state)?;
    let mut saved = store.get_sec_compiler_access()?;
    let revision = |policy: &xpanel_state::SecCompilerAccessPolicy| {
        panel_config_revision("compiler-access", &json!(policy))
    };
    if matches!(method, "PUT" | "POST") {
        let current = saved.as_ref().map(|r| r.policy.clone()).unwrap_or_default();
        require_revision(
            body,
            &revision(&current),
            "compiler access policy changed; reload before saving",
        )?;
        let policy: xpanel_state::SecCompilerAccessPolicy =
            serde_json::from_value(body["policy"].clone()).map_err(|_| {
                xpanel_err(
                    ErrorCode::Validation,
                    "policy must be { restricted, accountIds }",
                )
            })?;
        if let Some(unknown) = policy
            .account_ids
            .iter()
            .find(|id| !accounts.iter().any(|a| a.id == **id))
        {
            return Err(xpanel_err(
                ErrorCode::Validation,
                format!("account {unknown} does not exist"),
            ));
        }
        let next = xpanel_state::types::SecRecord {
            version: 1,
            policy: validate_sec_compiler_access_policy(&policy)?,
            updated_at: now_iso_utc(),
        };
        save_and_apply(
            state,
            &xpanel_state::paths::server_file("compiler-access.json"),
            saved.as_ref().map(|r| json!(r)).as_ref(),
            &json!(next),
            actor,
            "The host refused this compiler policy; the previous policy stays active",
            "compiler_access_refused",
        )
        .await?;
        saved = Some(next);
    }
    let policy = saved.as_ref().map(|r| &r.policy);
    let shown = policy.cloned().unwrap_or_default();
    Ok(json!({
        "state": if saved.is_some() { "saved" } else { "default" },
        "revision": revision(&shown),
        "policy": shown,
        "updatedAt": saved.as_ref().map(|r| &r.updated_at),
        "accounts": accounts.iter().map(|a| json!({
            "id": a.id,
            "username": a.username,
            "jailedShell": a.shell == xpanel_core::ShellAccess::Jailed,
        })).collect::<Vec<_>>(),
        "observation": compiler_access::observe(
            state.executor.as_ref(), state.os.family, policy, &accounts,
        ).await,
    }))
}

/// Process limits for the accounts with a shell, off until root turns them on. The answer reads
/// the limits file, the PAM session and the account slices.
async fn handle_fork_bomb(
    state: &AgentAppState,
    method: &str,
    body: &Value,
    actor: &str,
) -> Result<Value> {
    let key = fork_bomb::STATE_KEY;
    let mut enabled = fork_bomb::enabled(state.store.root_dir())?;
    let revision = |on: bool| compute_rev(key, &json!({ "enabled": on }));
    if matches!(method, "PUT" | "POST") {
        require_revision(
            body,
            &revision(enabled),
            "fork-bomb policy changed; reload before saving",
        )?;
        let next = body["policy"]["enabled"].as_bool().ok_or_else(|| {
            xpanel_err(
                ErrorCode::Validation,
                "policy.enabled must be true or false",
            )
        })?;
        let previous = read_tool_state(state, key)?;
        save_and_apply(
            state,
            &tool_state_rel(key)?,
            previous.as_ref(),
            &json!({ "enabled": next, "updatedAt": now_iso_utc() }),
            actor,
            "The host refused the shell limits; the previous setting stays active",
            "shell_limits_refused",
        )
        .await?;
        enabled = next;
    }
    Ok(json!({
        "revision": revision(enabled),
        "policy": { "enabled": enabled },
        "observation": fork_bomb::observe(
            state.executor.as_ref(), enabled, &saved_accounts(state)?,
        ).await,
    }))
}

fn saved_accounts(state: &AgentAppState) -> Result<Vec<xpanel_core::Account>> {
    Ok(state
        .store
        .list_account_records()?
        .into_iter()
        .map(|r| r.account)
        .collect())
}

const FAIL2BAN_CLIENT: &str = "/usr/bin/fail2ban-client";

/// Only an observed missing client means not installed. An inaccessible path, stopped
/// daemon or malformed response provides no evidence about the number of jails.
fn fail2ban_jails(
    present: std::io::Result<bool>,
    status: Option<&str>,
) -> std::result::Result<Vec<String>, &'static str> {
    match present {
        Ok(false) => return Err("not_installed"),
        Err(_) => return Err("unavailable"),
        Ok(true) => (),
    }
    let raw = status.ok_or("unavailable")?;
    let names = raw
        .lines()
        .find_map(|line| line.split_once("Jail list:").map(|(_, names)| names))
        .ok_or("unavailable")?;
    let jails: Vec<String> = names
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect();
    if let Some(count) = raw
        .lines()
        .find_map(|line| line.split_once("Number of jail:").map(|(_, n)| n.trim()))
        && count.parse::<usize>().ok() != Some(jails.len())
    {
        return Err("unavailable");
    }
    Ok(jails)
}

async fn handle_intrusion_get(state: &AgentAppState) -> Result<Value> {
    let present = Path::new(FAIL2BAN_CLIENT).try_exists();
    let status = run_if_present(state, &[FAIL2BAN_CLIENT], &["status"]).await;
    let jail_names = match fail2ban_jails(present, status.as_deref()) {
        Ok(names) => names,
        Err(reason) => {
            return Ok(json!({
                "state": reason,
                "observedAt": now_iso_utc(),
                "jails": [],
                "unsupportedJails": 0,
                "jailsTruncated": false,
            }));
        }
    };
    let mut jails = Vec::new();
    for name in jail_names.iter().take(16) {
        let j_out = run_if_present(state, &[FAIL2BAN_CLIENT], &["status", name]).await;
        if let Some(jraw) = j_out {
            jails.push(parse_fail2ban_jail(name, &jraw));
        } else {
            jails.push(json!({
                "name": name,
                "state": "unavailable",
                "currentlyFailed": Value::Null,
                "totalFailed": Value::Null,
                "currentlyBanned": Value::Null,
                "totalBanned": Value::Null,
                "banned": [],
                "truncated": false,
            }));
        }
    }
    Ok(json!({
        "state": "read",
        "observedAt": now_iso_utc(),
        "jails": jails,
        "unsupportedJails": 0,
        "jailsTruncated": jail_names.len() > 16,
    }))
}

fn parse_fail2ban_jail(name: &str, raw: &str) -> Value {
    let extract_u64 = |prefix: &str| -> Option<u64> {
        raw.lines()
            .find(|l| l.contains(prefix))
            .and_then(|l| l.split(':').nth(1))
            .and_then(|v| v.trim().parse::<u64>().ok())
    };
    let banned: Vec<String> = raw
        .lines()
        .find(|l| l.contains("Banned IP list:"))
        .map(|l| {
            l.split("Banned IP list:")
                .nth(1)
                .unwrap_or("")
                .split_whitespace()
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    json!({
        "name": name,
        "state": "read",
        "currentlyFailed": extract_u64("Currently failed:"),
        "totalFailed": extract_u64("Total failed:"),
        "currentlyBanned": extract_u64("Currently banned:"),
        "totalBanned": extract_u64("Total banned:"),
        "banned": banned,
        "truncated": false,
    })
}

fn autoban_policy(state: &AgentAppState) -> Result<(bool, crate::ssh_autoban::Policy)> {
    match read_tool_state(state, "ssh-autoban")? {
        Some(saved) => Ok((true, crate::ssh_autoban::parse_policy(&saved)?)),
        None => Ok((false, crate::ssh_autoban::DEFAULT_POLICY)),
    }
}

fn autoban_ledger(state: &AgentAppState) -> Result<crate::ssh_autoban::Ledger> {
    Ok(read_tool_state(state, "ssh-autoban-bans")?
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default())
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// One SSH auto-ban pass; the agent runs it every minute and right after a policy change.
pub async fn enforce_ssh_autoban(state: &AgentAppState) -> Result<()> {
    let (_, policy) = autoban_policy(state)?;
    let ledger = autoban_ledger(state)?;
    if !policy.enabled && ledger.bans.is_empty() {
        return Ok(());
    }
    let live = crate::firewall_services::read_bans(&state.executor).await;
    if live.state != "read" {
        return Ok(());
    }
    let live: std::collections::BTreeSet<String> = live
        .bans
        .iter()
        .map(|b| b.address.split('/').next().unwrap_or_default().to_owned())
        .collect();
    let journal = if policy.enabled {
        state
            .executor
            .run_command(&crate::ssh_autoban::journal_argv(policy.window_min))
            .await
            .map(|r| r.stdout)
            .unwrap_or_default()
    } else {
        String::new()
    };
    let panel_access: Option<Value> =
        read_json_if_exists(&state.store.root_dir().join("server/sec-panel-access.json"))
            .unwrap_or(None);
    let allowlist = crate::ssh_autoban::allowlist_from_panel_access(panel_access.as_ref());
    let pass = crate::ssh_autoban::plan(&policy, &journal, &live, &ledger, &allowlist, unix_now());
    let mut ledger = pass.ledger;
    for (address, secs) in &pass.add {
        let Some(argv) = crate::ssh_autoban::ban_argv(address, *secs) else {
            continue;
        };
        if !state.executor.run_command(&argv).await.is_ok_and(|r| r.ok) {
            // Not banned on the host: keep the ledger truthful and retry on the next pass.
            ledger
                .bans
                .retain(|b| b.address != *address || live.contains(address));
        }
    }
    for address in &pass.remove {
        if let Some(argv) = crate::ssh_autoban::unban_argv(address) {
            let _ = state.executor.run_command(&argv).await;
        }
    }
    write_tool_state(state, "ssh-autoban-bans", &json!(ledger))
}

async fn handle_ssh_autoban(state: &AgentAppState, method: &str, body: &Value) -> Result<Value> {
    let (saved, mut policy) = autoban_policy(state)?;
    let mut revision = compute_rev("ssh-autoban", &json!(policy));
    let mut reconcile = Value::Null;
    if matches!(method, "PUT" | "POST") {
        check_expected_revision(
            body,
            &revision,
            "ssh-autoban policy changed; reload before saving",
        )?;
        policy = crate::ssh_autoban::parse_policy(body.get("policy").unwrap_or(&Value::Null))?;
        write_tool_state(state, "ssh-autoban", &json!(policy))?;
        revision = compute_rev("ssh-autoban", &json!(policy));
        reconcile = json!(match enforce_ssh_autoban(state).await {
            Ok(()) => "applied",
            Err(_) => "failed",
        });
    }
    let mut banned = crate::ssh_autoban::ban_entries(&autoban_ledger(state)?, &policy);
    let intrusion = handle_intrusion_get(state).await?;
    if let Some(jails) = intrusion.get("jails").and_then(Value::as_array) {
        for jail in jails {
            let jail_name = jail.get("name").and_then(Value::as_str).unwrap_or("sshd");
            for addr in jail
                .get("banned")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                banned.push(json!({
                    "address": addr,
                    "since": Value::Null,
                    "until": Value::Null,
                    "reason": "fail2ban active ban",
                    "jail": jail_name,
                }));
            }
        }
    }
    let source = if intrusion.get("state").and_then(Value::as_str) == Some("read") {
        "agent"
    } else {
        "state"
    };
    Ok(json!({
        "state": if saved || matches!(method, "PUT" | "POST") { "saved" } else { "default" },
        "enforcement": if policy.enabled { "enforced" } else { "disabled" },
        "policy": policy,
        "revision": revision,
        "banned": banned,
        "source": source,
        "reconcile": reconcile,
    }))
}

async fn handle_ssh_unban(state: &AgentAppState, body: &Value) -> Result<Value> {
    let address = body
        .get("address")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "address is required"))?;
    let jail = body
        .get("jail")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("sshd");
    if jail == "xpanel" {
        let argv = crate::ssh_autoban::unban_argv(address)
            .ok_or_else(|| xpanel_err(ErrorCode::Validation, "address must be an IP address"))?;
        let mut ledger = autoban_ledger(state)?;
        crate::ssh_autoban::record_unban(&mut ledger, address, unix_now());
        write_tool_state(state, "ssh-autoban-bans", &json!(ledger))?;
        let res = state.executor.run_command(&argv).await?;
        return Ok(json!({ "ok": res.ok, "address": address, "jail": jail }));
    }
    if first_existing(&[FAIL2BAN_CLIENT]).is_none() {
        return Err(xpanel_err(
            ErrorCode::EngineUnavailable,
            "fail2ban-client is not installed on this host",
        ));
    }
    let res = state
        .executor
        .run_command(&[
            FAIL2BAN_CLIENT.to_owned(),
            "set".to_owned(),
            jail.to_owned(),
            "unbanip".to_owned(),
            address.to_owned(),
        ])
        .await?;
    Ok(json!({ "ok": res.ok, "address": address, "jail": jail, "stdout": res.stdout }))
}

async fn handle_isolation_get(state: &AgentAppState, account: Option<&str>) -> Result<Value> {
    let records = state.store.list_account_records()?;
    let accounts: Vec<Value> = records
        .iter()
        .map(|a| {
            json!({
                "username": a.account.username,
                "status": if a.account.status == xpanel_core::AccountStatus::Suspended { "suspended" } else { "active" },
            })
        })
        .collect();
    let report = match account.map(str::trim).filter(|s| !s.is_empty()) {
        Some(uname) => Some(build_isolation_report(state, uname).await?),
        None => None,
    };
    Ok(json!({
        "accounts": accounts,
        "report": report,
    }))
}

async fn build_isolation_report(state: &AgentAppState, username: &str) -> Result<Value> {
    let acc = state
        .store
        .get_account_by_username(username)?
        .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "account not found"))?;
    let mut checks = Vec::new();
    let passwd_ok = fs::read_to_string("/etc/passwd")
        .ok()
        .map(|txt| txt.lines().any(|l| l.starts_with(&format!("{username}:"))))
        .unwrap_or(false);
    checks.push(json!({
        "id": "unix-account",
        "state": if passwd_ok { "ok" } else { "drift" },
        "expected": format!("passwd entry for {username}"),
        "observed": if passwd_ok { "present" } else { "missing" },
    }));
    let home_path = Path::new(&acc.account.home);
    let home_check = match fs::metadata(home_path) {
        Ok(meta) => {
            let mode = meta.permissions().mode() & 0o777;
            let world_readable = (mode & 0o007) != 0;
            json!({
                "id": "home-permissions",
                "state": if !world_readable { "ok" } else { "drift" },
                "expected": "no world access (<= 0750)",
                "observed": format!("{mode:04o}"),
            })
        }
        Err(_) => json!({
            "id": "home-permissions",
            "state": "unavailable",
            "expected": &acc.account.home,
            "observed": "home directory not present",
        }),
    };
    checks.push(home_check);
    let slice_unit = format!("xpanel-{}.slice", acc.account.uid);
    let shown = run_if_present(
        state,
        &["/usr/bin/systemctl", "/bin/systemctl"],
        &[
            "show",
            &slice_unit,
            "--property=FragmentPath",
            "--property=ActiveState",
        ],
    )
    .await;
    checks.push(slice_check(&slice_unit, shown.as_deref()));
    let abi = run_if_present(state, &[crate::compiler::BIND_GUARD], &["--abi"])
        .await
        .and_then(|out| out.trim().parse::<i64>().ok());
    checks.push(bind_guard_check(abi));

    let mut ok_count = 0usize;
    let mut drift_count = 0usize;
    let mut unavail_count = 0usize;
    for c in &checks {
        match c.get("state").and_then(Value::as_str) {
            Some("ok") => ok_count += 1,
            Some("drift") => drift_count += 1,
            _ => unavail_count += 1,
        }
    }
    let overall = if drift_count > 0 {
        "drift"
    } else if ok_count > 0 {
        "ok"
    } else {
        "unavailable"
    };
    Ok(json!({
        "username": acc.account.username,
        "uid": acc.account.uid,
        "status": if acc.account.status == xpanel_core::AccountStatus::Suspended { "suspended" } else { "active" },
        "observedAt": now_iso_utc(),
        "state": overall,
        "counts": { "ok": ok_count, "drift": drift_count, "unavailable": unavail_count },
        "checks": checks,
    }))
}

/// The slice that holds the plan limits of every account process. systemd answers for any slice
/// name, so only a slice with a unit file counts; it is inactive while no process runs in it.
fn slice_check(unit: &str, shown: Option<&str>) -> Value {
    let value = |key: &str| {
        shown?
            .lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
    };
    let active = value("ActiveState").unwrap_or("");
    let (state, observed) = match value("FragmentPath") {
        _ if active.is_empty() => ("unavailable", "systemd did not answer"),
        None | Some("") => ("drift", "no limits are loaded for this slice"),
        Some(_) if active == "active" => ("ok", "active"),
        Some(_) if active == "inactive" => ("ok", "limits loaded, no process is running"),
        Some(_) => ("drift", active),
    };
    json!({ "id": "systemd-slice", "state": state, "expected": unit, "observed": observed })
}

/// The TCP bind guard every account process starts under, from the installed guard's own report
/// of the kernel's Landlock ABI (`None`: the guard is not installed or did not answer).
fn bind_guard_check(abi: Option<i64>) -> Value {
    let expected = "TCP bind limited to the application's own port (Landlock ABI 4 or later)";
    let (state, observed) = match abi {
        None => ("drift", "xpanel-bind-guard is not installed".to_owned()),
        Some(n) if n >= 4 => ("ok", format!("Landlock ABI {n}")),
        Some(0) => (
            "unavailable",
            "Landlock is not enabled in this kernel; only systemd SocketBindDeny applies, and only where systemd has BPF".to_owned(),
        ),
        Some(n) => (
            "unavailable",
            format!("Landlock ABI {n} cannot restrict TCP bind; only systemd SocketBindDeny applies, and only where systemd has BPF"),
        ),
    };
    json!({ "id": "tcp-bind-guard", "state": state, "expected": expected, "observed": observed })
}

/// What an account's SSH login shell sees. Every other process of an account always runs in its own
/// view, so these switches reach login shells only, and none is on until root turns it on.
async fn handle_isolation_policy(
    state: &AgentAppState,
    method: &str,
    body: &Value,
    actor: &str,
) -> Result<Value> {
    let key = shell_jail::STATE_KEY;
    let mut policy = shell_jail::read(state.store.root_dir())?;
    let accounts = saved_accounts(state)?;
    if matches!(method, "PUT" | "POST") {
        require_revision(
            body,
            &compute_rev(key, &json!(policy)),
            "isolation policy changed; reload before saving",
        )?;
        let next = shell_jail::parse(&body["policy"])?;
        if let Some(e) = next
            .exceptions
            .iter()
            .find(|e| !accounts.iter().any(|a| a.username == e.username))
        {
            return Err(xpanel_err(
                ErrorCode::Validation,
                format!("account {} does not exist", e.username),
            ));
        }
        shell_jail::require_host(&next, |p| Path::new(p).exists())?;
        let previous = read_tool_state(state, key)?;
        save_and_apply(
            state,
            &tool_state_rel(key)?,
            previous.as_ref(),
            &json!(next),
            actor,
            "The host refused this login shell view; the previous one stays active",
            "shell_view_refused",
        )
        .await?;
        policy = next;
    }
    Ok(json!({
        "revision": compute_rev(key, &json!(policy)),
        "policy": policy,
        "observation": {
            "application": shell_jail::application(
                &policy,
                &shell_jail::home_bases(accounts.iter()),
                |p| fs::read_to_string(p).ok(),
            ),
        },
    }))
}

/// The protocols and ciphers of the Web Disk and calendar listeners. `applied` only while every
/// listener on the host carries them.
async fn handle_webdisk_tls(
    state: &AgentAppState,
    method: &str,
    body: &Value,
    actor: &str,
) -> Result<Value> {
    let key = "webdisk-tls";
    let root = state.store.root_dir();
    let (mut policy, mut saved) = dav_tls_policy(Some(root))?;
    if matches!(method, "PUT" | "POST") {
        require_revision(
            body,
            &compute_rev(key, &json!(policy)),
            "webdisk-tls policy changed; reload before saving",
        )?;
        let next: PanelTlsPolicy = serde_json::from_value(body["policy"].clone())
            .ok()
            .and_then(|p| validate_panel_tls_policy(&p).ok())
            .ok_or_else(|| {
                xpanel_err(
                    ErrorCode::Validation,
                    "policy must be { protocols, ciphers } with TLSv1.2 or TLSv1.3 and an OpenSSL cipher list",
                )
            })?;
        save_and_apply(
            state,
            &tool_state_rel(key)?,
            read_tool_state(state, key)?.as_ref(),
            &json!(next),
            actor,
            "The host refused this TLS policy; the previous policy stays active",
            "webdisk_tls_refused",
        )
        .await?;
        policy = next;
        saved = "saved";
    }
    let vhosts = xpanel_os::profiles::profile_for_supported_os(&state.os)?
        .paths
        .nginx_vhost_dir;
    let accounts = saved_accounts(state)?;
    let files = std::iter::once(format!("{vhosts}/xpanel-dav.conf")).chain(
        accounts
            .iter()
            .map(|a| xpanel_os::account_config::nginx_dav(&a.username)),
    );
    Ok(json!({
        "state": saved,
        "revision": compute_rev(key, &json!(policy)),
        "policy": policy,
        "observation": dav_tls_observation(
            &policy,
            files.filter_map(|f| fs::read_to_string(f).ok()),
        ),
    }))
}

/// How many Web Disk and calendar listeners carry exactly this policy.
fn dav_tls_observation(policy: &PanelTlsPolicy, files: impl Iterator<Item = String>) -> Value {
    let expected = dav_tls_lines(policy);
    let (mut listeners, mut matching) = (0usize, 0usize);
    for text in files {
        listeners += text.matches("ssl_protocols ").count();
        matching += text.matches(expected.as_str()).count();
    }
    json!({
        "application": match (listeners, matching) {
            (0, _) => "no_listener",
            (l, m) if l == m => "applied",
            _ => "drift",
        },
        "listeners": listeners,
        "matching": matching,
    })
}

/// The saved custom rules with the host's ModSecurity state. A save changes only the staged
/// rules and engine; the deployed ones change only through deploy and discard.
fn handle_waf_rules(state: &AgentAppState, method: &str, body: &Value) -> Result<Value> {
    let mut policy = read_tool_state(state, "waf-rules")?.unwrap_or_else(crate::waf::default_rules);
    let rev = compute_rev("waf-rules", &policy);
    if matches!(method, "PUT" | "POST") {
        require_revision(body, &rev, "WAF rules changed; reload before saving")?;
        let mut next = crate::waf::parse_rules(body.get("policy").unwrap_or(body))?;
        next["deployed"] = policy["deployed"].clone();
        next["deployedEngine"] = policy["deployedEngine"].clone();
        write_tool_state(state, "waf-rules", &next)?;
        policy = next;
    }
    Ok(json!({
        "revision": compute_rev("waf-rules", &policy),
        "policy": policy,
        "modsecurity": modsecurity_state(state)?,
    }))
}

fn require_revision(body: &Value, current: &str, message: &str) -> Result<()> {
    match body.get("expectedRevision").and_then(Value::as_str) {
        Some(expected) if expected == current => Ok(()),
        Some(_) => {
            let mut e = xpanel_err(ErrorCode::Conflict, message);
            e.detail.insert("stateChanged".to_owned(), json!(false));
            Err(e)
        }
        None => Err(xpanel_err(
            ErrorCode::Validation,
            "expectedRevision is required",
        )),
    }
}

/// ModSecurity on this host for the saved WAF policy: `verified`, `off` or `host_gated`.
fn modsecurity_state(state: &AgentAppState) -> Result<Value> {
    let enabled =
        read_json_if_exists::<Value>(&state.store.root_dir().join("server/sec-waf.json"))?
            .and_then(|r| r["policy"]["modsecurity"].as_bool())
            .unwrap_or(true);
    Ok(crate::waf::modsecurity_for(
        enabled,
        state.os.family,
        &crate::waf::HostProbe,
        &Value::Null,
        &[],
    )
    .1)
}

/// Deploy makes the staged rules live; discard puts the deployed ones back into the draft. A
/// deploy is applied at once, and a web server that refuses it keeps the previous rules, in the
/// saved state too.
async fn change_waf_rules(
    state: &AgentAppState,
    body: &Value,
    deploy: bool,
    actor: &str,
) -> Result<Value> {
    if body.as_object().is_none_or(|o| o.len() != 1) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "only expectedRevision is accepted",
        ));
    }
    let saved = read_tool_state(state, "waf-rules")?
        .ok_or_else(|| xpanel_err(ErrorCode::PreconditionFailed, "there are no saved rules"))?;
    require_revision(
        body,
        &compute_rev("waf-rules", &saved),
        "WAF rules changed; reload before saving",
    )?;
    let mut next = saved.clone();
    if deploy {
        let modsec = modsecurity_state(state)?;
        let enabled_rules = saved["staged"]
            .as_array()
            .is_some_and(|r| r.iter().any(|x| x["enabled"] == json!(true)));
        if enabled_rules && modsec["state"] != json!("verified") {
            let mut e = xpanel_err(
                ErrorCode::EngineUnavailable,
                "ModSecurity is not active on this server, so these rules would protect nothing",
            );
            e.detail.insert("reason".to_owned(), json!("host_gated"));
            e.detail.insert("modsecurity".to_owned(), modsec);
            e.detail.insert("stateChanged".to_owned(), json!(false));
            return Err(e);
        }
        next["deployed"] = saved["staged"].clone();
        next["deployedEngine"] = saved["engine"].clone();
    } else {
        next["staged"] = saved["deployed"].clone();
        next["engine"] = saved["deployedEngine"].clone();
    }
    let revision = compute_rev("waf-rules", &next);
    if !deploy {
        write_tool_state(state, "waf-rules", &next)?;
        return Ok(json!({ "revision": revision, "policy": next }));
    }
    save_and_apply(
        state,
        &tool_state_rel("waf-rules")?,
        Some(&saved),
        &next,
        actor,
        "the web server refused these rules; the previous rules stay active",
        "waf_rules_refused",
    )
    .await?;
    Ok(json!({ "revision": revision, "policy": next, "reconcile": "applied" }))
}

/// The live edge: the module, the CRS and whether the running nginx.conf carries the WAF lists
/// and ModSecurity (read from the file, never from saved state).
fn waf_status(state: &AgentAppState) -> Value {
    let paths = crate::waf::modsec_paths(state.os.family);
    let probe = crate::waf::HostProbe;
    let main = xpanel_os::profiles::profile_for_supported_os(&state.os)
        .ok()
        .and_then(|p| fs::read_to_string(format!("{}/nginx.conf", p.paths.nginx_root)).ok());
    let crs_dir = paths
        .crs_dirs
        .iter()
        .find(|d| crate::waf::Probe::dir(&probe, d))
        .copied();
    let crs_version = crs_dir
        .and_then(|d| fs::read_to_string(format!("{d}/crs-setup.conf")).ok())
        .and_then(|t| {
            t.lines().take(12).find_map(|l| {
                let at = l.find(" ver.")? + 5;
                let v: String = l[at..]
                    .chars()
                    .take_while(|c| c.is_ascii_digit() || *c == '.')
                    .collect();
                (v.split('.').count() == 3).then_some(v)
            })
        });
    json!({
        "observedAt": now_iso_utc(),
        "modsecurity": modsecurity_state(state).unwrap_or(Value::Null),
        "connector": { "nginx": crate::waf::Probe::file(&probe, paths.nginx_module) },
        "crs": { "dir": crs_dir, "version": crs_version },
        "active": {
            "lists": main.as_ref().map(|m| m.contains("# xPanel WAF: server-wide lists")),
            "modsecurity": main.as_ref().map(|m| m.lines().any(|l| l.trim() == "modsecurity on;")),
        },
    })
}

fn handle_waf_vendors(state: &AgentAppState, method: &str, body: &Value) -> Result<Value> {
    let default_policy = json!({
        "crsDisabledFiles": [],
        "vendors": [
            {
                "id": "owasp-crs",
                "name": "OWASP Core Rule Set",
                "description": "Generic attack detection rule set for ModSecurity",
                "version": "4.x",
                "enabled": false,
                "autoUpdate": false,
                "disabledFiles": [],
            }
        ],
    });
    handle_simple_policy(state, method, "waf-vendors", body, default_policy)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_web_disk_policy_is_applied_only_when_every_listener_carries_it() {
        let (default, _) = dav_tls_policy(None).unwrap();
        let strict = PanelTlsPolicy {
            protocols: vec!["TLSv1.3".to_owned()],
            ..default.clone()
        };
        let seen = |files: &[String]| {
            dav_tls_observation(&strict, files.iter().cloned())["application"].clone()
        };
        let (old, new) = (dav_tls_lines(&default), dav_tls_lines(&strict));
        assert_eq!(seen(&[]), "no_listener");
        assert_eq!(seen(&[new.repeat(2), new.clone()]), "applied");
        assert_eq!(seen(&[new, old]), "drift");
    }

    #[test]
    fn the_slice_check_needs_a_loaded_unit_file() {
        let state = |shown: Option<&str>| slice_check("xpanel-20001.slice", shown)["state"].clone();
        assert_eq!(state(None), "unavailable");
        assert_eq!(
            state(Some("FragmentPath=\nActiveState=inactive\n")),
            "drift"
        );
        let file = "FragmentPath=/etc/systemd/system/xpanel-20001.slice\nActiveState=";
        for (active, expected) in [("active", "ok"), ("inactive", "ok"), ("failed", "drift")] {
            assert_eq!(state(Some(&format!("{file}{active}\n"))), expected);
        }
    }

    #[test]
    fn fail2ban_distinguishes_absence_from_an_unreadable_or_empty_service() {
        assert_eq!(fail2ban_jails(Ok(false), None), Err("not_installed"));
        assert_eq!(
            fail2ban_jails(Err(std::io::ErrorKind::PermissionDenied.into()), None),
            Err("unavailable")
        );
        for status in [
            None,
            Some(""),
            Some("Status"),
            Some("Number of jail: 1\nJail list: "),
        ] {
            assert_eq!(fail2ban_jails(Ok(true), status), Err("unavailable"));
        }
        assert!(
            fail2ban_jails(Ok(true), Some("Number of jail: 0\nJail list: "))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            fail2ban_jails(
                Ok(true),
                Some("Status\n|- Number of jail: 2\n`- Jail list: sshd, dovecot")
            )
            .unwrap(),
            ["sshd", "dovecot"]
        );
    }

    #[test]
    fn bind_guard_check_reports_the_kernel_capability() {
        assert_eq!(bind_guard_check(Some(6))["state"], "ok");
        assert_eq!(bind_guard_check(Some(6))["observed"], "Landlock ABI 6");
        assert_eq!(bind_guard_check(Some(4))["state"], "ok");
        assert_eq!(bind_guard_check(Some(3))["state"], "unavailable");
        assert_eq!(bind_guard_check(Some(0))["state"], "unavailable");
        assert_eq!(bind_guard_check(None)["state"], "drift");
        assert_eq!(bind_guard_check(None)["id"], "tcp-bind-guard");
    }
}
