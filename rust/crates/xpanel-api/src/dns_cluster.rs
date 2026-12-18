//! DNS cluster members (`server/dns/cluster.json`, mode 0600): outbound members this server
//! pushes zones to, each with its TLS key pin and the token it issued us sealed with the server
//! secret, and inbound members allowed to call this server, kept as a token hash only. No view
//! carries a token, a sealed token or a hash.
//!
//! A member is proved over its pinned channel (address, key and token) before it is saved, and
//! zones travel over the same channel; both run in the host agent (`xpanel_agent::dns_cluster`),
//! which gets the unsealed tokens for one request only.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::RngExt;
use serde_json::{Map, Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_os::dns_cluster::{
    TOKEN_PREFIX, is_hex64, is_token, member_address as address, member_name as name,
    member_pin as pin, member_port as port, member_role as role, member_token,
};
use xpanel_state::StateStore;

use crate::routes::ApiError;
use crate::session::{now_iso_utc, sha256_hex};

const PATH: &str = "dns/cluster.json";
const MAX_PEERS: usize = 16;
const DEFAULT_THRESHOLD: u64 = 10;
const SEAL_PURPOSE: &str = "dns-cluster-token-seal";
/// IV, GCM tag and the 48-byte token, hex encoded.
const SEALED_HEX_LEN: usize = (12 + 16 + 48) * 2;

fn unchanged(code: ErrorCode, message: &str, reason: Option<&str>) -> XpanelError {
    let mut err = XpanelError::new(code, message);
    err.detail.insert("stateChanged".to_owned(), json!(false));
    if let Some(r) = reason {
        err.detail.insert("reason".to_owned(), json!(r));
    }
    err
}

fn invalid(message: &str) -> XpanelError {
    unchanged(ErrorCode::Validation, message, None)
}

fn threshold(v: &Value) -> Result<u64> {
    v.as_u64()
        .filter(|t| (1..=1000).contains(t))
        .ok_or_else(|| invalid("the failure threshold must be 1 to 1000"))
}

fn is_stamp(v: &Value) -> bool {
    v.as_str().is_some_and(|s| {
        s.len() == 24
            && time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339)
                .is_ok()
    })
}

fn keys_are(o: &Map<String, Value>, keys: &[&str]) -> bool {
    o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k))
}

fn default_config() -> Value {
    json!({ "version": 1, "enabled": false, "failureThreshold": DEFAULT_THRESHOLD, "members": [], "inbound": [], "updatedAt": null })
}

/// The saved file under its exact grammar, or None when it needs review.
fn parse(raw: Option<&Value>) -> Option<Value> {
    let Some(raw) = raw else {
        return Some(default_config());
    };
    let o = raw.as_object()?;
    let lists_ok = |k: &str| o[k].as_array().is_some_and(|l| l.len() <= MAX_PEERS);
    if !keys_are(
        o,
        &[
            "version",
            "enabled",
            "failureThreshold",
            "members",
            "inbound",
            "updatedAt",
        ],
    ) || o["version"] != 1
        || !o["enabled"].is_boolean()
        || threshold(&o["failureThreshold"]).is_err()
        || !lists_ok("members")
        || !lists_ok("inbound")
        || !(o["updatedAt"].is_null() || is_stamp(&o["updatedAt"]))
    {
        return None;
    }
    let mut names = Vec::new();
    for m in o["members"].as_array()? {
        let m = m.as_object()?;
        let ok = keys_are(
            m,
            &[
                "name",
                "address",
                "port",
                "pin",
                "tokenSealed",
                "role",
                "createdAt",
            ],
        ) && name(&m["name"]).is_ok_and(|n| n == m["name"])
            && address(&m["address"]).is_ok_and(|a| a == m["address"])
            && port(&m["port"]).is_ok()
            && pin(&m["pin"]).is_ok()
            && m["tokenSealed"].as_str().is_some_and(is_sealed)
            && role(&m["role"]).is_ok()
            && is_stamp(&m["createdAt"]);
        if !ok || names.contains(&&m["name"]) {
            return None;
        }
        names.push(&m["name"]);
    }
    let mut inbound = Vec::new();
    for i in o["inbound"].as_array()? {
        let i = i.as_object()?;
        let ok = keys_are(
            i,
            &[
                "name",
                "address",
                "tokenHash",
                "hint",
                "issuedBy",
                "createdAt",
            ],
        ) && name(&i["name"]).is_ok_and(|n| n == i["name"])
            && address(&i["address"]).is_ok_and(|a| a == i["address"])
            && i["tokenHash"].as_str().is_some_and(is_hex64)
            && i["hint"].as_str().is_some_and(|h| {
                h.len() == 4
                    && h.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            })
            && i["issuedBy"].as_str().is_some_and(|s| s.len() <= 64)
            && is_stamp(&i["createdAt"]);
        if !ok || inbound.contains(&&i["name"]) {
            return None;
        }
        inbound.push(&i["name"]);
    }
    Some(raw.clone())
}

fn is_sealed(v: &str) -> bool {
    v.len() == SEALED_HEX_LEN && v.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A member token sealed with the server secret, hex encoded as it is saved.
pub fn seal_token(token: &str, server_secret: &str) -> std::result::Result<String, ApiError> {
    Ok(hex::encode(crate::session::seal_secret_blob(
        SEAL_PURPOSE,
        token.as_bytes(),
        server_secret,
    )?))
}

pub fn unseal_token(sealed: &str, server_secret: &str) -> std::result::Result<String, ApiError> {
    let corrupt = (
        "a saved member token could not be unsealed; save the member token again",
        ErrorCode::PreconditionFailed,
    );
    let raw = hex::decode(sealed).map_err(|_| ApiError::unchanged(corrupt.1, corrupt.0))?;
    let bytes = crate::session::unseal_secret_blob(SEAL_PURPOSE, &raw, server_secret, corrupt)?;
    String::from_utf8(bytes)
        .ok()
        .filter(|t| is_token(t))
        .ok_or_else(|| ApiError::unchanged(corrupt.1, corrupt.0))
}

/// Covers the sealed tokens, which are never shown, never the token bytes.
fn revision(config: Option<&Value>) -> String {
    sha256_hex(
        &config
            .cloned()
            .unwrap_or_else(|| json!({ "invalid": true }))
            .to_string(),
    )
}

fn read(store: &StateStore) -> Result<(Option<Value>, Option<Value>)> {
    let raw = store.server_settings().read_value_if_exists(PATH)?;
    let config = parse(raw.as_ref());
    Ok((raw, config))
}

/// `GET /api/server/dns-cluster` as saved; the route adds what the host agent observed.
pub fn view(store: &StateStore) -> Result<Value> {
    let (raw, config) = read(store)?;
    Ok(view_of(raw.is_some(), config.as_ref()))
}

fn view_of(saved: bool, config: Option<&Value>) -> Value {
    let Some(c) = config else {
        return json!({
            "state": "invalid", "revision": revision(None), "enabled": false, "failureThreshold": null,
            "members": [], "inbound": [], "conflicts": [], "pin": null, "observation": "unavailable",
        });
    };
    let strip = |list: &Value, hidden: &[&str]| -> Vec<Value> {
        list.as_array()
            .into_iter()
            .flatten()
            .map(|item| {
                let mut item = item.clone();
                if let Some(o) = item.as_object_mut() {
                    for k in hidden {
                        o.remove(*k);
                    }
                }
                item
            })
            .collect()
    };
    let members: Vec<Value> = strip(&c["members"], &["tokenSealed"])
        .into_iter()
        .map(|mut m| {
            m["runtime"] = Value::Null;
            m
        })
        .collect();
    json!({
        "state": if saved { "saved" } else { "default" },
        "revision": revision(Some(c)),
        "enabled": c["enabled"],
        "failureThreshold": c["failureThreshold"],
        "updatedAt": c["updatedAt"],
        "members": members,
        "inbound": strip(&c["inbound"], &["tokenHash", "issuedBy"]),
        "conflicts": [],
        "pin": null,
        "observation": "unavailable",
    })
}

/// Adds what the host agent observed (`GET /host/dns-cluster`) to a view: each saved member's
/// runtime, the zones that did not land, and this server's own pin. Without an answer the view
/// says `observation: unavailable` and claims nothing.
pub fn with_runtime(mut view: Value, host: Option<&Value>) -> Value {
    let Some(host) = host.filter(|h| h["members"].is_object() && h["conflicts"].is_array()) else {
        return view;
    };
    let names: Vec<Value> = view["members"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| m["name"].clone())
        .collect();
    for m in view["members"].as_array_mut().into_iter().flatten() {
        let n = m["name"].as_str().unwrap_or("").to_owned();
        m["runtime"] = host["members"].get(&n).cloned().unwrap_or(Value::Null);
    }
    view["conflicts"] = json!(
        host["conflicts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|c| names.contains(&c["member"]))
            .cloned()
            .collect::<Vec<_>>()
    );
    view["pin"] = host["pin"].clone();
    view["observation"] = json!("read");
    view
}

fn exact(body: &Value, keys: &[&str]) -> Result<Map<String, Value>> {
    body.as_object()
        .filter(|o| keys_are(o, keys))
        .cloned()
        .ok_or_else(|| invalid("unsupported request fields"))
}

/// Checks the caller's revision, applies `change`, saves with mode 0600 and reads it back.
fn write(
    store: &StateStore,
    body: &Map<String, Value>,
    change: impl FnOnce(&mut Value) -> Result<()>,
) -> Result<Value> {
    let expected = body["expectedRevision"]
        .as_str()
        .filter(|r| is_hex64(r))
        .ok_or_else(|| invalid("the exact observed revision is required"))?;
    let (_, config) = read(store)?;
    let mut next = config.ok_or_else(|| {
        unchanged(
            ErrorCode::PreconditionFailed,
            "the saved DNS cluster configuration is invalid",
            Some("cluster_config_invalid"),
        )
    })?;
    if revision(Some(&next)) != expected {
        return Err(unchanged(
            ErrorCode::Conflict,
            "the DNS cluster configuration changed; reload before saving",
            None,
        ));
    }
    change(&mut next)?;
    next["updatedAt"] = json!(now_iso_utc());
    if parse(Some(&next)).is_none() {
        return Err(invalid(
            "the change would make the cluster configuration invalid",
        ));
    }
    store.server_settings().write_json(PATH, &next)?;
    let back = store.server_settings().read_value_if_exists(PATH)?;
    if back.as_ref() != Some(&next) {
        let mut err = XpanelError::new(
            ErrorCode::ServiceUnavailable,
            "the cluster configuration could not be verified; review before retrying",
        );
        err.detail.insert("stateChanged".into(), json!(true));
        err.detail
            .insert("verificationRequired".into(), json!(true));
        return Err(err);
    }
    Ok(view_of(true, Some(&next)))
}

/// `PUT /api/server/dns-cluster`.
pub fn put_settings(store: &StateStore, body: &Value) -> Result<Value> {
    let b = exact(body, &["enabled", "failureThreshold", "expectedRevision"])?;
    let enabled = b["enabled"]
        .as_bool()
        .ok_or_else(|| invalid("enabled must be true or false"))?;
    let failure_threshold = threshold(&b["failureThreshold"])?;
    write(store, &b, |c| {
        c["enabled"] = json!(enabled);
        c["failureThreshold"] = json!(failure_threshold);
        Ok(())
    })
}

fn random_token() -> String {
    let mut raw = [0u8; 32];
    rand::rng().fill(&mut raw[..]);
    format!("{TOKEN_PREFIX}{}", URL_SAFE_NO_PAD.encode(raw))
}

/// `POST /api/server/dns-cluster/inbound`: the token is shown once, in this answer only.
pub fn issue_inbound(store: &StateStore, body: &Value, issued_by: &str) -> Result<Value> {
    let b = exact(body, &["name", "address", "expectedRevision"])?;
    let (n, a) = (name(&b["name"])?, address(&b["address"])?);
    let token = random_token();
    let entry = json!({
        "name": n, "address": a, "tokenHash": sha256_hex(&token), "hint": &token[token.len() - 4..],
        "issuedBy": issued_by, "createdAt": now_iso_utc(),
    });
    let mut v = write(store, &b, |c| {
        let list = c["inbound"]
            .as_array_mut()
            .ok_or_else(|| invalid("inbound"))?;
        if list.len() >= MAX_PEERS {
            return Err(invalid("at most 16 inbound members can be saved"));
        }
        if list.iter().any(|i| i["name"] == n) {
            return Err(unchanged(
                ErrorCode::Conflict,
                "that member already has a token; remove it first",
                Some("member_exists"),
            ));
        }
        list.push(entry);
        Ok(())
    })?;
    v["token"] = json!(token);
    Ok(v)
}

fn remove(store: &StateStore, list: &str, raw_name: &str, body: &Value) -> Result<Value> {
    let b = exact(body, &["expectedRevision"])?;
    let n = name(&json!(raw_name))?;
    write(store, &b, |c| {
        let items = c[list].as_array_mut().ok_or_else(|| invalid(list))?;
        let before = items.len();
        items.retain(|i| i["name"] != n.as_str());
        if items.len() == before {
            return Err(unchanged(
                ErrorCode::NotFound,
                "the member is not saved",
                None,
            ));
        }
        Ok(())
    })
}

/// `DELETE /api/server/dns-cluster/inbound/{name}`: the member's token stops working.
pub fn revoke_inbound(store: &StateStore, raw_name: &str, body: &Value) -> Result<Value> {
    remove(store, "inbound", raw_name, body)
}

/// `DELETE /api/server/dns-cluster/members/{name}`.
pub fn remove_member(store: &StateStore, raw_name: &str, body: &Value) -> Result<Value> {
    remove(store, "members", raw_name, body)
}

/// `POST /api/server/dns-cluster/members` as the page sends it: the member, with the token it
/// issued us, in the shape the host agent proves it in.
pub fn new_member(body: &Value) -> Result<Value> {
    let b = exact(
        body,
        &[
            "name",
            "address",
            "port",
            "pin",
            "token",
            "role",
            "expectedRevision",
        ],
    )?;
    Ok(json!({
        "name": name(&b["name"])?, "address": address(&b["address"])?, "port": port(&b["port"])?,
        "pin": pin(&b["pin"])?, "token": member_token(&b["token"])?, "role": role(&b["role"])?,
    }))
}

/// Saves a member the host agent proved: `{ name, address, port, pin, role, tokenSealed, expectedRevision }`.
pub fn add_member(store: &StateStore, body: &Value) -> Result<Value> {
    let b = exact(
        body,
        &[
            "name",
            "address",
            "port",
            "pin",
            "role",
            "tokenSealed",
            "expectedRevision",
        ],
    )?;
    let member = json!({
        "name": name(&b["name"])?, "address": address(&b["address"])?, "port": port(&b["port"])?,
        "pin": pin(&b["pin"])?, "role": role(&b["role"])?, "createdAt": now_iso_utc(),
        "tokenSealed": b["tokenSealed"].as_str().filter(|t| is_sealed(t)).ok_or_else(|| invalid("the sealed token is invalid"))?,
    });
    write(store, &b, |c| {
        let list = c["members"]
            .as_array_mut()
            .ok_or_else(|| invalid("members"))?;
        if list.len() >= MAX_PEERS {
            return Err(invalid("at most 16 members can be saved"));
        }
        if list.iter().any(|m| m["name"] == member["name"]) {
            return Err(unchanged(
                ErrorCode::Conflict,
                "that member is already saved",
                Some("member_exists"),
            ));
        }
        list.push(member);
        Ok(())
    })
}

/// `PUT /api/server/dns-cluster/members/{name}`: `{ role, pin, tokenSealed, expectedRevision }`.
/// A new pin or token reaches here only after the host agent proved it.
pub fn update_member(store: &StateStore, raw_name: &str, body: &Value) -> Result<Value> {
    let b = exact(body, &["role", "pin", "tokenSealed", "expectedRevision"])?;
    let n = name(&json!(raw_name))?;
    let r = role(&b["role"])?;
    let new_pin = match &b["pin"] {
        Value::Null => None,
        p => Some(pin(p)?),
    };
    let sealed = match &b["tokenSealed"] {
        Value::Null => None,
        t => Some(
            t.as_str()
                .filter(|t| is_sealed(t))
                .ok_or_else(|| invalid("the sealed token is invalid"))?
                .to_owned(),
        ),
    };
    write(store, &b, |c| {
        let m = c["members"]
            .as_array_mut()
            .and_then(|l| l.iter_mut().find(|m| m["name"] == n.as_str()))
            .ok_or_else(|| unchanged(ErrorCode::NotFound, "the member is not saved", None))?;
        m["role"] = json!(r);
        if let Some(p) = new_pin {
            m["pin"] = json!(p);
        }
        if let Some(t) = sealed {
            m["tokenSealed"] = json!(t);
        }
        Ok(())
    })
}

/// The saved settings and the members a pass or a check needs, sealed tokens included.
/// Never answered to a caller: the route unseals the tokens for the host agent only.
pub struct Saved {
    pub enabled: bool,
    pub threshold: u64,
    pub members: Vec<Value>,
}

pub fn saved(store: &StateStore) -> Result<Saved> {
    let (_, config) = read(store)?;
    let c = config.ok_or_else(|| {
        unchanged(
            ErrorCode::PreconditionFailed,
            "the saved DNS cluster configuration is invalid",
            Some("cluster_config_invalid"),
        )
    })?;
    Ok(Saved {
        enabled: c["enabled"] == true,
        threshold: c["failureThreshold"].as_u64().unwrap_or(DEFAULT_THRESHOLD),
        members: c["members"].as_array().cloned().unwrap_or_default(),
    })
}

/// The saved member named `raw_name`.
pub fn saved_member(saved: &Saved, raw_name: &str) -> Result<Value> {
    let n = name(&json!(raw_name))?;
    saved
        .members
        .iter()
        .find(|m| m["name"] == n.as_str())
        .cloned()
        .ok_or_else(|| unchanged(ErrorCode::NotFound, "the member is not saved", None))
}

/// `POST /api/server/dns-cluster/sync` as the page sends it, in the host agent's terms: the
/// `*-all` modes push this server's zones to the members, the `*-here` modes pull theirs here,
/// and the `one-*` modes name one zone.
pub fn sync_request(body: &Value) -> Result<(Value, Option<String>)> {
    let b = exact(body, &["mode", "zone", "member", "includeMissing", "force"])?;
    let mode = b["mode"].as_str().unwrap_or("");
    if !["all-all", "one-all", "all-here", "one-here"].contains(&mode)
        || !b["includeMissing"].is_boolean()
        || !b["force"].is_boolean()
    {
        return Err(invalid("unsupported sync request"));
    }
    let member = match &b["member"] {
        Value::Null => None,
        m => Some(name(m)?),
    };
    let one = mode.starts_with("one-");
    let zone = match b["zone"].as_str() {
        Some(z) if one => xpanel_core::validation::validate_domain_name(z).ok(),
        None if !one && b["zone"].is_null() => None,
        _ => return Err(invalid("a one-zone sync names exactly one zone")),
    };
    if one && zone.is_none() {
        return Err(invalid("a one-zone sync names exactly one zone"));
    }
    let push = mode.ends_with("-all");
    if b["force"] == true && !(push && zone.is_some() && member.is_some()) {
        return Err(invalid("overwriting needs one zone pushed to one member"));
    }
    Ok((
        json!({
            "mode": if push { "push" } else { "pull" }, "zone": zone, "includeMissing": b["includeMissing"],
            "force": b["force"], "all": member.is_none(),
        }),
        member,
    ))
}

/// The inbound member a call presents a token of, with the root it acts for, when the cluster is
/// on. `Err` names the refusal the caller gets: `token_invalid` (401) or `cluster_disabled` (403).
pub fn inbound_for(store: &StateStore, token: &str) -> std::result::Result<Value, &'static str> {
    let config = read(store)
        .ok()
        .and_then(|(_, c)| c)
        .ok_or("cluster_config_invalid")?;
    let digest = sha256_hex(token);
    let peer = config["inbound"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|i| {
            is_token(token)
                && i["tokenHash"]
                    .as_str()
                    .is_some_and(|h| crate::csrf::constant_time_eq(h.as_bytes(), digest.as_bytes()))
        })
        .cloned()
        .ok_or("token_invalid")?;
    if config["enabled"] != true {
        return Err("cluster_disabled");
    }
    Ok(peer)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "unit-test-server-secret-32-bytes!!";

    fn member(sealed: &str) -> Value {
        json!({
            "name": "ns2.example.com", "address": "192.0.2.2", "port": 2087, "pin": "b".repeat(64),
            "tokenSealed": sealed, "role": "synchronize", "createdAt": "2026-12-01T00:00:00.000Z",
        })
    }

    #[test]
    fn views_never_carry_tokens_and_tokens_are_sealed_at_rest() {
        let token = random_token();
        let sealed = seal_token(&token, SECRET).unwrap();
        assert!(is_sealed(&sealed) && !sealed.contains(&token));
        assert_eq!(unseal_token(&sealed, SECRET).unwrap(), token);
        assert!(unseal_token(&sealed, "another-server-secret-32-bytes!!!!").is_err());
        let mut c = default_config();
        c["members"] = json!([member(&sealed)]);
        c["inbound"] = json!([{ "name": "ns3.example.com", "address": "192.0.2.3", "tokenHash": "c".repeat(64),
            "hint": "abcd", "issuedBy": "root", "createdAt": "2026-12-01T00:00:00.000Z" }]);
        let parsed = parse(Some(&c)).unwrap();
        let v = view_of(true, Some(&parsed));
        let text = v.to_string();
        assert!(
            !text.contains(&sealed)
                && !text.contains(&"c".repeat(64))
                && !text.contains("issuedBy")
        );
        assert_eq!(v["members"][0]["pin"], "b".repeat(64));
        assert_eq!(v["observation"], "unavailable");
        let mut other = parsed.clone();
        other["members"][0]["tokenSealed"] = json!(seal_token(&token, SECRET).unwrap());
        assert_ne!(revision(Some(&parsed)), revision(Some(&other)));
        let mut plain = c.clone();
        plain["members"][0]["tokenSealed"] = json!(token);
        assert!(parse(Some(&plain)).is_none());
        assert_eq!(view_of(true, None)["state"], "invalid");
        // What the agent observed is shown for saved members only.
        let host = json!({ "members": { "ns2.example.com": { "state": "ok", "failures": 0 }, "gone.example.com": {} },
            "conflicts": [{ "member": "ns2.example.com", "zone": "a.example" }, { "member": "gone.example.com", "zone": "b.example" }],
            "pin": "d".repeat(64) });
        let seen = with_runtime(v.clone(), Some(&host));
        assert_eq!(seen["members"][0]["runtime"]["state"], "ok");
        assert_eq!(seen["conflicts"].as_array().unwrap().len(), 1);
        assert_eq!(
            (seen["observation"].clone(), seen["pin"].clone()),
            (json!("read"), json!("d".repeat(64)))
        );
        assert_eq!(with_runtime(v, None)["observation"], "unavailable");
    }

    #[test]
    fn sync_requests_map_the_page_modes_to_push_and_pull() {
        let req = |mode: &str, zone: Value, member: Value, force: bool| {
            sync_request(
                &json!({ "mode": mode, "zone": zone, "member": member, "includeMissing": false, "force": force }),
            )
        };
        let (body, member) = req("one-all", json!("example.com"), Value::Null, false).unwrap();
        assert_eq!(
            (body["mode"].clone(), body["zone"].clone(), member),
            (json!("push"), json!("example.com"), None)
        );
        let (body, _) = req("all-here", Value::Null, Value::Null, false).unwrap();
        assert_eq!(
            (body["mode"].clone(), body["all"].clone()),
            (json!("pull"), json!(true))
        );
        assert!(req("one-all", Value::Null, Value::Null, false).is_err());
        assert!(req("all-all", json!("example.com"), Value::Null, false).is_err());
        assert!(
            req(
                "one-here",
                json!("example.com"),
                json!("ns2.example.com"),
                true
            )
            .is_err()
        );
        assert!(req("one-all", json!("example.com"), Value::Null, true).is_err());
        assert!(
            req(
                "one-all",
                json!("example.com"),
                json!("ns2.example.com"),
                true
            )
            .is_ok()
        );
        assert!(req("push", Value::Null, Value::Null, false).is_err());
        assert!(is_token(&random_token()));
    }
}
