//! DNS workspace views and changes over the saved zones: the BIND zone file export and import
//! preview, the xWHM DNS tools (overview, bulk TTL), the hostname A record, the system
//! resolvers, and the DNSSEC rollover record kept beside the host's key store. Host reads and
//! DNSSEC changes run in the agent (`xpanel_agent::dns_host`).

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use uuid::Uuid;
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_os::dns::{
    MAX_TTL, parse_bind_zone, published_zone_records, render_bind_zone, validate_record,
};
use xpanel_os::{RecordInput, ZoneRecord, ZoneRecordType};
use xpanel_state::paths::RESOLVERS_FILE;
use xpanel_state::server_settings::revision_of;
use xpanel_state::{DnsRecord, DnsRecordType, DnsZoneState, MutationOptions, StateStore};

const TTL_ZONES_MAX: usize = 32;
const ZONE_TEXT_MAX: usize = 512 * 1024;
/// Resolver caches keep the old DNSKEY set for its TTL; the server's key cache adds up to 60 s.
const CACHE_MARGIN_SECS: i64 = 90;

fn invalid(message: &str) -> XpanelError {
    XpanelError::new(ErrorCode::Validation, message)
}

fn with_reason(mut e: XpanelError, reason: &str) -> XpanelError {
    e.detail.insert("stateChanged".into(), Value::Bool(false));
    e.detail.insert("reason".into(), json!(reason));
    e
}

fn exact_keys(body: &Map<String, Value>, keys: &[&str]) -> Result<()> {
    if body.len() == keys.len() && keys.iter().all(|k| body.contains_key(*k)) {
        Ok(())
    } else {
        Err(invalid(&format!(
            "exactly {} are required",
            keys.join(", ")
        )))
    }
}

/// The revision a zone write must name: a digest of the saved zone.
pub(crate) fn zone_revision(zone: &DnsZoneState) -> String {
    revision_of(&serde_json::to_value(zone).unwrap_or(Value::Null))
}

fn record_type(r: &DnsRecord) -> Option<ZoneRecordType> {
    serde_json::to_value(r.r#type)
        .ok()
        .and_then(|v| v.as_str().and_then(ZoneRecordType::parse))
}

/// A saved record in the validator's canonical form, as the published zone carries it.
fn canonical(zone: &str, r: &DnsRecord) -> Result<ZoneRecord> {
    validate_record(&RecordInput {
        zone: zone.into(),
        name: r.name.clone(),
        record_type: record_type(r)
            .ok_or_else(|| invalid("unsupported saved record type"))?
            .as_str()
            .into(),
        ttl: r.ttl,
        content: r.content.clone(),
        priority: r.priority,
    })
}

fn get_zone(store: &StateStore, name: &str) -> Result<DnsZoneState> {
    store
        .get_zone(name)?
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "DNS zone not found"))
}

/// The saved zone as BIND text, from the same records and SOA the generation compiler
/// publishes; serving-time additions such as mail keys are not saved records.
pub(crate) fn zone_file(store: &StateStore, name: &str) -> Result<Value> {
    let zone = get_zone(store, name)?;
    let primary = store
        .get_server_settings()?
        .and_then(|s| s.settings.nameservers.first().cloned());
    let saved = zone
        .records
        .iter()
        .filter_map(|r| {
            Some(ZoneRecord {
                zone: zone.name.clone(),
                name: r.name.clone(),
                record_type: record_type(r)?,
                ttl: r.ttl,
                content: r.content.clone(),
                priority: r.priority,
            })
        })
        .collect();
    let records = published_zone_records(
        &zone.name,
        u64::from(zone.serial),
        primary.as_deref(),
        saved,
    );
    Ok(json!({
        "zone": zone.name,
        "fileName": format!("{}.db", zone.name),
        "text": render_bind_zone(&zone.name, &records)?,
    }))
}

fn identity(r: &ZoneRecord) -> (String, &'static str, String, Option<u16>) {
    (
        r.name.clone(),
        r.record_type.as_str(),
        r.content.clone(),
        r.priority,
    )
}

fn shown(r: &ZoneRecord) -> String {
    match r.priority {
        Some(p) => format!("{} {p} {}", r.ttl, r.content),
        None => format!("{} {}", r.ttl, r.content),
    }
}

/// Parses a zone file against the saved zone. Nothing is stored: the page saves the returned
/// records through the guarded zone route.
pub(crate) fn zone_file_preview(store: &StateStore, name: &str, body: &Value) -> Result<Value> {
    let obj = body
        .as_object()
        .ok_or_else(|| invalid("the zone file text is required"))?;
    exact_keys(obj, &["text"])?;
    let text = obj["text"]
        .as_str()
        .filter(|t| t.len() <= ZONE_TEXT_MAX)
        .ok_or_else(|| invalid("the zone file text is required (at most 512 KiB)"))?;
    let zone = get_zone(store, name)?;
    let parsed = parse_bind_zone(text, &zone.name)?;
    let imported: Vec<ZoneRecord> = parsed
        .records
        .into_iter()
        .filter(|r| r.record_type != ZoneRecordType::Soa)
        .collect();
    let mut saved = Vec::new();
    for r in &zone.records {
        saved.push((r.id.clone(), canonical(&zone.name, r)?));
    }
    let mut differences = Vec::new();
    for r in &imported {
        match saved.iter().find(|(_, s)| identity(s) == identity(r)) {
            None => differences.push(json!({ "name": r.name, "type": r.record_type.as_str(), "current": null, "imported": shown(r), "action": "add" })),
            Some((_, s)) if s.ttl != r.ttl => differences.push(json!({ "name": r.name, "type": r.record_type.as_str(), "current": shown(s), "imported": shown(r), "action": "change" })),
            Some(_) => {}
        }
    }
    for (_, s) in &saved {
        if !imported.iter().any(|r| identity(r) == identity(s)) {
            differences.push(json!({ "name": s.name, "type": s.record_type.as_str(), "current": shown(s), "imported": null, "action": "remove" }));
        }
    }
    let records: Vec<Value> = imported
        .iter()
        .map(|r| {
            let id = saved
                .iter()
                .find(|(_, s)| identity(s) == identity(r))
                .map(|(id, _)| id.clone())
                .unwrap_or_else(|| Uuid::new_v4().to_string());
            let mut row = json!({ "id": id, "name": r.name, "type": r.record_type.as_str(), "ttl": r.ttl, "content": r.content });
            if let Some(p) = r.priority {
                row["priority"] = json!(p);
            }
            row
        })
        .collect();
    Ok(json!({
        "zone": zone.name,
        "revision": zone_revision(&zone),
        "differences": differences,
        "skipped": parsed.skipped,
        "records": records,
    }))
}

fn ttl_range(zone: &DnsZoneState) -> (Value, Value) {
    let ttls = zone.records.iter().map(|r| r.ttl);
    (json!(ttls.clone().min()), json!(ttls.max()))
}

fn listed_zones(store: &StateStore) -> Result<Vec<DnsZoneState>> {
    let mut zones = store.list_zones(None)?;
    zones.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(zones)
}

/// Every saved zone with its revision, record count and TTL range.
pub(crate) fn overview(store: &StateStore) -> Result<Value> {
    let zones: Vec<Value> = listed_zones(store)?
        .iter()
        .map(|z| {
            let (min, max) = ttl_range(z);
            json!({ "zone": z.name, "revision": zone_revision(z), "records": z.records.len(), "minTtl": min, "maxTtl": max })
        })
        .collect();
    Ok(json!({ "observedAt": xpanel_state::now_iso_utc(), "zones": zones }))
}

fn host_key(name: &str) -> String {
    name.trim_end_matches('.').to_ascii_lowercase()
}

/// Each zone's own NS records beside the nameservers its owner's zones are given: the
/// reseller's when it has them, the server's otherwise.
pub(crate) fn nameserver_report(store: &StateStore) -> Result<Value> {
    let server = store
        .get_server_settings()?
        .map(|s| s.settings.nameservers)
        .unwrap_or_default();
    let resellers: BTreeMap<String, Vec<String>> = store
        .list_resellers()?
        .into_iter()
        .filter(|r| !r.nameservers.is_empty())
        .map(|r| (r.id, r.nameservers))
        .collect();
    let owners: BTreeMap<String, String> = store
        .list_stored_accounts(None)?
        .into_iter()
        .filter_map(|a| Some((a.id, a.owner_id?)))
        .collect();
    let zones: Vec<Value> = store
        .list_zones(None)?
        .iter()
        .map(|z| {
            let own: BTreeSet<String> = z
                .records
                .iter()
                .filter(|r| r.r#type == DnsRecordType::Ns)
                .filter_map(|r| canonical(&z.name, r).ok())
                .filter(|r| r.name == "@")
                .map(|r| host_key(&r.content))
                .collect();
            let expected: BTreeSet<String> = z
                .account_id
                .as_ref()
                .and_then(|a| owners.get(a))
                .and_then(|owner| resellers.get(owner))
                .unwrap_or(&server)
                .iter()
                .map(|n| host_key(n))
                .collect();
            let state = if expected.is_empty() {
                "unset"
            } else if own == expected {
                "aligned"
            } else {
                "mismatch"
            };
            json!({ "zone": z.name, "records": z.records.len(), "nameservers": own, "expected": expected, "state": state })
        })
        .collect();
    Ok(json!({ "nameservers": server, "zones": zones }))
}

fn ttl_of(body: &Map<String, Value>) -> Result<u32> {
    body.get("ttl")
        .and_then(Value::as_u64)
        .filter(|t| (1..=u64::from(MAX_TTL)).contains(t))
        .map(|t| t as u32)
        .ok_or_else(|| invalid(&format!("ttl must be an integer in 1..={MAX_TTL} seconds")))
}

fn zone_list(body: &Map<String, Value>) -> Result<&Vec<Value>> {
    body.get("zones")
        .and_then(Value::as_array)
        .filter(|z| (1..=TTL_ZONES_MAX).contains(&z.len()))
        .ok_or_else(|| invalid(&format!("1..{TTL_ZONES_MAX} zones are required")))
}

fn distinct(names: &[String]) -> Result<()> {
    let set: std::collections::BTreeSet<&String> = names.iter().collect();
    if set.len() == names.len() {
        Ok(())
    } else {
        Err(invalid("each zone may be listed once"))
    }
}

/// What a bulk TTL change would do to each named zone.
pub(crate) fn ttl_preview(store: &StateStore, body: &Value) -> Result<Value> {
    let obj = body
        .as_object()
        .ok_or_else(|| invalid("a JSON object is required"))?;
    exact_keys(obj, &["ttl", "zones"])?;
    let ttl = ttl_of(obj)?;
    let names = zone_list(obj)?
        .iter()
        .map(|z| {
            z.as_str()
                .map(str::to_owned)
                .ok_or_else(|| invalid("zones must be saved zone names"))
        })
        .collect::<Result<Vec<_>>>()?;
    distinct(&names)?;
    let mut rows = Vec::new();
    for name in names {
        let row = match store.get_zone(&name)? {
            None => {
                json!({ "zone": name, "state": "not-found", "revision": null, "records": 0, "changes": 0, "minTtl": null, "maxTtl": null })
            }
            Some(z) => {
                let changes = z.records.iter().filter(|r| r.ttl != ttl).count();
                let (min, max) = ttl_range(&z);
                json!({
                    "zone": name, "state": if changes > 0 { "ready" } else { "unchanged" },
                    "revision": zone_revision(&z), "records": z.records.len(), "changes": changes,
                    "minTtl": min, "maxTtl": max,
                })
            }
        };
        rows.push(row);
    }
    Ok(json!({ "observedAt": xpanel_state::now_iso_utc(), "ttl": ttl, "zones": rows }))
}

/// One revision-bound zone write per zone; a zone that changed since the preview is left alone.
pub(crate) fn ttl_apply(store: &StateStore, body: &Value, opts: &MutationOptions) -> Result<Value> {
    let obj = body
        .as_object()
        .ok_or_else(|| invalid("a JSON object is required"))?;
    exact_keys(obj, &["ttl", "zones"])?;
    let ttl = ttl_of(obj)?;
    let mut wanted = Vec::new();
    for item in zone_list(obj)? {
        let zone = item.as_object().filter(|o| o.len() == 2);
        let name = zone.and_then(|o| o.get("zone")).and_then(Value::as_str);
        let expected = zone
            .and_then(|o| o.get("expectedZoneRevision"))
            .and_then(Value::as_str)
            .filter(|r| r.len() == 64 && r.bytes().all(|b| b.is_ascii_hexdigit()));
        match (name, expected) {
            (Some(n), Some(e)) => wanted.push((n.to_owned(), e.to_owned())),
            _ => {
                return Err(invalid(
                    "each zone needs exactly its name and expectedZoneRevision",
                ));
            }
        }
    }
    distinct(&wanted.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>())?;
    let mut results = Vec::new();
    for (name, expected) in wanted {
        let row = |state: &str, revision: Option<String>, changes: usize| json!({ "zone": name, "state": state, "revision": revision, "changes": changes });
        let Some(mut zone) = store.get_zone(&name)? else {
            results.push(row("not-found", None, 0));
            continue;
        };
        if zone_revision(&zone) != expected {
            results.push(row("conflict", None, 0));
            continue;
        }
        let changes = zone.records.iter().filter(|r| r.ttl != ttl).count();
        if changes == 0 {
            results.push(row("unchanged", Some(expected), 0));
            continue;
        }
        zone.serial = zone.serial.saturating_add(1);
        for r in &mut zone.records {
            r.ttl = ttl;
        }
        let saved = store.upsert_zone(&zone, opts)?;
        results.push(row("applied", Some(zone_revision(&saved)), changes));
    }
    let applied = results.iter().any(|r| r["state"] == "applied");
    // The answer leaves only after the host applied the saved zones.
    Ok(
        json!({ "ttl": ttl, "results": results, "reconcile": if applied { "applied" } else { "not-needed" } }),
    )
}

/// Adds or replaces the hostname's A record in its longest saved parent zone, or creates a
/// zone for the hostname with the server's nameservers.
pub(crate) fn hostname_record(
    store: &StateStore,
    body: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    let obj = body
        .as_object()
        .ok_or_else(|| invalid("a JSON object is required"))?;
    if obj.keys().any(|k| k != "ip") {
        return Err(invalid("only ip is accepted"));
    }
    let settings = store
        .get_server_settings()?
        .map(|s| s.settings)
        .ok_or_else(|| {
            with_reason(
                XpanelError::new(
                    ErrorCode::PreconditionFailed,
                    "the server settings are not saved",
                ),
                "server_settings_missing",
            )
        })?;
    let hostname = settings.hostname.trim_end_matches('.').to_ascii_lowercase();
    let raw = match obj.get("ip") {
        Some(v) => v.as_str().map(str::to_owned),
        None => store
            .get_ip_pool()?
            .into_iter()
            .find(|e| e.version == 4 && e.is_primary)
            .map(|e| e.address),
    };
    let ip = raw
        .and_then(|a| a.trim().parse::<std::net::Ipv4Addr>().ok())
        .ok_or_else(|| {
            with_reason(
                invalid("an IPv4 address is required: none is given or saved as primary"),
                "hostname_address_required",
            )
        })?
        .to_string();
    let parent = store
        .list_zones(None)?
        .into_iter()
        .filter(|z| hostname == z.name || hostname.ends_with(&format!(".{}", z.name)))
        .max_by_key(|z| z.name.len());
    let created = parent.is_none();
    let zone_name = parent.as_ref().map_or(hostname.clone(), |z| z.name.clone());
    let owner = if hostname == zone_name {
        "@".to_owned()
    } else {
        hostname[..hostname.len() - zone_name.len() - 1].to_owned()
    };
    let a_type = serde_json::from_value(json!("A")).map_err(|_| invalid("record type"))?;
    let ns_type = serde_json::from_value(json!("NS")).map_err(|_| invalid("record type"))?;
    let record = |name: &str, r#type, ttl, content: &str| DnsRecord {
        id: Uuid::new_v4().to_string(),
        zone: zone_name.clone(),
        name: name.to_owned(),
        r#type,
        ttl,
        content: content.to_owned(),
        priority: None,
    };
    let zone = match parent {
        Some(mut z) => {
            z.records
                .retain(|r| !(r.r#type == a_type && r.name == owner));
            z.records.push(record(&owner, a_type, 14400, &ip));
            z.serial = z.serial.saturating_add(1);
            z
        }
        None => DnsZoneState {
            id: Uuid::new_v4().to_string(),
            account_id: None,
            name: hostname.clone(),
            serial: 1,
            records: settings
                .nameservers
                .iter()
                .map(|ns| record("@", ns_type, 86400, ns))
                .chain([record("@", a_type, 14400, &ip)])
                .collect(),
            replica: None,
        },
    };
    store.upsert_zone(&zone, opts)?;
    Ok(json!({ "hostname": hostname, "ip": ip, "zone": zone_name, "created": created }))
}

/// `{ revision, resolvers }`; resolvers is null until saved.
pub(crate) fn resolvers_view(store: &StateStore) -> Result<Value> {
    let raw = store
        .server_settings()
        .read_value_if_exists(RESOLVERS_FILE)?;
    Ok(json!({
        "revision": revision_of(raw.as_ref().unwrap_or(&Value::Null)),
        "resolvers": raw.as_ref().map_or(Value::Null, |r| r["resolvers"].clone()),
    }))
}

/// Saves two or three distinct resolver addresses against the expected revision.
pub(crate) fn resolvers_put(store: &StateStore, body: &Value) -> Result<Value> {
    let obj = body
        .as_object()
        .ok_or_else(|| invalid("a JSON object is required"))?;
    exact_keys(obj, &["resolvers", "expectedRevision"])?;
    let list = obj["resolvers"]
        .as_array()
        .filter(|a| (2..=3).contains(&a.len()))
        .ok_or_else(|| {
            with_reason(
                invalid("a primary and a secondary resolver are required, a tertiary is optional"),
                "resolver_count",
            )
        })?;
    let mut resolvers: Vec<String> = Vec::new();
    for item in list {
        let ip = item
            .as_str()
            .and_then(|s| s.trim().parse::<std::net::IpAddr>().ok())
            .ok_or_else(|| {
                with_reason(
                    invalid("each resolver must be an IPv4 or IPv6 address"),
                    "resolver_invalid",
                )
            })?
            .to_string();
        if resolvers.contains(&ip) {
            return Err(with_reason(
                invalid("each resolver may be listed once"),
                "resolver_duplicate",
            ));
        }
        resolvers.push(ip);
    }
    let current = resolvers_view(store)?;
    if obj["expectedRevision"].as_str() != current["revision"].as_str() {
        return Err(XpanelError::new(
            ErrorCode::Conflict,
            "the resolvers changed since they were loaded; reload and try again",
        ));
    }
    store
        .server_settings()
        .write_json(RESOLVERS_FILE, &json!({ "resolvers": resolvers }))?;
    resolvers_view(store)
}

// ---- DNSSEC rollovers -----------------------------------------------------------------------

fn rollover_file(zone: &str) -> String {
    format!("dns/dnssec/{zone}.json")
}

/// The started key rollovers of a zone.
pub(crate) fn read_rollovers(store: &StateStore, zone: &str) -> Result<Vec<Value>> {
    let Some(raw) = store
        .server_settings()
        .read_value_if_exists(&rollover_file(zone))?
    else {
        return Ok(Vec::new());
    };
    let list = raw["rollovers"].as_array().filter(|l| {
        raw["zone"] == zone
            && l.len() <= 6
            && l.iter().all(|r| {
                r["keyId"].is_u64()
                    && r["newKeyId"].is_u64()
                    && r["type"].is_string()
                    && r["notBefore"].as_str().and_then(epoch_of).is_some()
            })
    });
    list.cloned().ok_or_else(|| {
        with_reason(
            XpanelError::new(
                ErrorCode::PreconditionFailed,
                "saved DNSSEC rollovers require review",
            ),
            "dnssec_rollover_review",
        )
    })
}

fn epoch_of(iso: &str) -> Option<i64> {
    time::OffsetDateTime::parse(iso, &time::format_description::well_known::Rfc3339)
        .ok()
        .map(|t| t.unix_timestamp())
}

fn iso_of(epoch: i64) -> String {
    time::OffsetDateTime::from_unix_timestamp(epoch)
        .ok()
        .and_then(|t| {
            t.format(&time::format_description::well_known::Rfc3339)
                .ok()
        })
        .unwrap_or_default()
}

fn now_epoch() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}

/// `{ view, rollovers }`, each rollover marked ready once resolver caches let go of the old keys.
pub(crate) fn dnssec_view(view: Value, rollovers: &[Value]) -> Value {
    let now = now_epoch();
    let rollovers: Vec<Value> = rollovers
        .iter()
        .map(|r| {
            let mut r = r.clone();
            let ready = r["notBefore"]
                .as_str()
                .and_then(epoch_of)
                .is_some_and(|t| now >= t);
            r["ready"] = json!(ready);
            r
        })
        .collect();
    json!({ "view": view, "rollovers": rollovers })
}

/// The browser body as the agent request: finishing a KSK rollover needs the registrar's new DS
/// confirmed. Also checks the rollover record. Returns the agent request, whose fields the agent
/// checks exactly.
pub(crate) fn dnssec_request(store: &StateStore, zone: &str, body: &Value) -> Result<Value> {
    let mut req = body
        .as_object()
        .cloned()
        .ok_or_else(|| invalid("unsupported DNSSEC change"))?;
    let ds_updated = req.remove("dsUpdated");
    let op = req.get("op").and_then(Value::as_str).unwrap_or("");
    if op == "read" {
        return Err(invalid("unsupported DNSSEC change"));
    }
    if ds_updated
        .as_ref()
        .is_some_and(|d| op != "rollover-finish" || !d.is_boolean())
    {
        return Err(invalid("unsupported DNSSEC change"));
    }
    let before = read_rollovers(store, zone)?;
    let key = |k: &str| req.get(k).and_then(Value::as_u64);
    if op == "rollover-start" && before.iter().any(|r| r["keyId"].as_u64() == key("keyId")) {
        return Err(with_reason(
            XpanelError::new(ErrorCode::Conflict, "this key is already being rolled over"),
            "rollover_started",
        ));
    }
    if op == "rollover-finish" {
        let started = before
            .iter()
            .find(|r| {
                r["keyId"].as_u64() == key("keyId") && r["newKeyId"].as_u64() == key("newKeyId")
            })
            .ok_or_else(|| {
                with_reason(
                    XpanelError::new(
                        ErrorCode::PreconditionFailed,
                        "no rollover was started for these keys",
                    ),
                    "rollover_not_started",
                )
            })?;
        if started["notBefore"]
            .as_str()
            .and_then(epoch_of)
            .is_none_or(|t| now_epoch() < t)
        {
            let mut e = with_reason(
                XpanelError::new(
                    ErrorCode::PreconditionFailed,
                    "resolver caches may still hold the old keys",
                ),
                "rollover_wait",
            );
            e.detail
                .insert("notBefore".into(), started["notBefore"].clone());
            return Err(e);
        }
        if started["type"] != "ZSK" && ds_updated != Some(Value::Bool(true)) {
            return Err(with_reason(
                XpanelError::new(
                    ErrorCode::PreconditionFailed,
                    "confirm that the registrar publishes the new DS record first",
                ),
                "rollover_ds_unconfirmed",
            ));
        }
    }
    Ok(Value::Object(req))
}

/// Keeps the rollover record in step with the keys the host now holds.
pub(crate) fn record_rollovers(
    store: &StateStore,
    zone: &str,
    request: &Value,
    reply: &Value,
) -> Result<Vec<Value>> {
    let before = read_rollovers(store, zone)?;
    let present: Vec<u64> = reply["view"]["keys"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|k| k["id"].as_u64())
        .collect();
    let mut rollovers: Vec<Value> = before
        .iter()
        .filter(|r| {
            r["keyId"].as_u64().is_some_and(|k| present.contains(&k))
                && r["newKeyId"].as_u64().is_some_and(|k| present.contains(&k))
        })
        .cloned()
        .collect();
    let op = request["op"].as_str().unwrap_or("");
    if op == "rollover-finish" {
        rollovers.retain(|r| r["keyId"] != request["keyId"]);
    }
    if op == "rollover-start"
        && let [added] = reply["addedKeyIds"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[])
    {
        let kind = reply["view"]["keys"]
            .as_array()
            .and_then(|k| k.iter().find(|k| k["id"] == request["keyId"]))
            .map(|k| k["type"].clone())
            .unwrap_or(Value::Null);
        let ttl = reply["view"]["dnskeyTtl"].as_i64().unwrap_or(86_400);
        let now = now_epoch();
        rollovers.push(json!({
            "keyId": request["keyId"], "newKeyId": added, "type": kind,
            "startedAt": iso_of(now), "notBefore": iso_of(now + ttl + CACHE_MARGIN_SECS),
        }));
    }
    if rollovers != before {
        store.server_settings().write_json(
            &rollover_file(zone),
            &json!({ "zone": zone, "rollovers": rollovers }),
        )?;
    }
    Ok(rollovers)
}

// ---- SPF for every account zone -------------------------------------------------------------

pub(crate) const MAIL_AUTH_FILE: &str = "dns/mail-auth.json";

/// Adds the server's address to an SPF policy before its `all` or `redirect=` term, keeping
/// every other term; None when it already lists it.
pub(crate) fn spf_with_address(spf: &str, address: std::net::IpAddr) -> Option<String> {
    let term = match address {
        std::net::IpAddr::V4(a) => format!("ip4:{a}"),
        std::net::IpAddr::V6(a) => format!("ip6:{a}"),
    };
    let words: Vec<&str> = spf.split_whitespace().collect();
    if words
        .iter()
        .any(|w| w.trim_start_matches('+').eq_ignore_ascii_case(&term))
    {
        return None;
    }
    let at = words
        .iter()
        .position(|w| {
            let l = w.to_ascii_lowercase();
            l.trim_start_matches(['+', '?', '~', '-']) == "all" || l.starts_with("redirect=")
        })
        .unwrap_or(words.len());
    let added = format!("+{term}");
    let mut out: Vec<&str> = words[..at].to_vec();
    out.push(&added);
    out.extend(&words[at..]);
    Some(out.join(" "))
}

/// Publishes the server's primary address in the SPF policy of every account zone: a zone
/// without a policy gets `v=spf1 +a +mx +ip4:<address> ~all`. The generation applied after
/// this save publishes the records.
pub(crate) fn mail_auth(store: &StateStore, opts: &MutationOptions) -> Result<Value> {
    let address: std::net::IpAddr = store
        .get_ip_pool()?
        .into_iter()
        .find(|e| e.version == 4 && e.is_primary)
        .and_then(|e| e.address.parse().ok())
        .ok_or_else(|| {
            with_reason(
                XpanelError::new(ErrorCode::PreconditionFailed, "no primary address is saved"),
                "hostname_address_required",
            )
        })?;
    let txt = serde_json::from_value(json!("TXT")).map_err(|_| invalid("record type"))?;
    let (mut updated, mut kept, mut zones) = (0, 0, 0);
    for mut zone in store.list_zones(None)? {
        if zone.account_id.is_none() {
            continue;
        }
        zones += 1;
        let spf = zone.records.iter_mut().find(|r| {
            r.r#type == txt && r.name == "@" && r.content.to_ascii_lowercase().starts_with("v=spf1")
        });
        match spf {
            Some(r) => match spf_with_address(&r.content, address) {
                Some(content) => r.content = content,
                None => {
                    kept += 1;
                    continue;
                }
            },
            None => zone.records.push(DnsRecord {
                id: Uuid::new_v4().to_string(),
                zone: zone.name.clone(),
                name: "@".into(),
                r#type: txt,
                ttl: 14400,
                content: spf_with_address("v=spf1 +a +mx ~all", address).unwrap_or_default(),
                priority: None,
            }),
        }
        zone.serial = zone.serial.saturating_add(1);
        store.upsert_zone(&zone, opts)?;
        updated += 1;
    }
    let job = json!({
        "job": {
            "status": "saved",
            "finishedAt": xpanel_state::now_iso_utc(),
            "detail": { "zones": zones, "address": address.to_string(), "updated": updated, "kept": kept },
        }
    });
    store.server_settings().write_json(MAIL_AUTH_FILE, &job)?;
    Ok(job)
}
