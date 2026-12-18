//! Account dynamic DNS credentials (`/api/account/dynamic-dns`): the owner creates, rotates and
//! deletes the credentials a dyndns2 client (ddclient) signs `/nic/update` with. The registry is
//! `xpanel_state::dynamic_dns`; only the secret's SHA-256 is saved and the secret is returned
//! once, as `issued`. The agent serves `/nic/update` and changes the zone record.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::RngExt;
use serde_json::{Map, Value, json};
use xpanel_core::{AccountStatus, ErrorCode, Result, XpanelError};
use xpanel_state::StateStore;
use xpanel_state::dynamic_dns::{
    self, DynamicDnsEntry, LIMIT, has_cname, is_hostname, matching_records, owned_by, public_entry,
    revision, sha256_hex,
};

use crate::routes::CallerContext;
use crate::session::now_iso_utc;

fn unchanged(code: ErrorCode, message: &str) -> XpanelError {
    let mut err = XpanelError::new(code, message);
    err.detail.insert("stateChanged".to_owned(), json!(false));
    err
}

fn random_b64(len: usize) -> String {
    let mut raw = vec![0u8; len];
    rand::rng().fill(raw.as_mut_slice());
    URL_SAFE_NO_PAD.encode(raw)
}

fn account(store: &StateStore, account_id: &str) -> Result<xpanel_state::StoredAccount> {
    store
        .get_account_by_id(account_id)?
        .filter(|a| a.status == AccountStatus::Active)
        .ok_or_else(|| unchanged(ErrorCode::NotFound, "hosting account not found"))
}

fn view_of(
    store: &StateStore,
    acc: &xpanel_state::StoredAccount,
    rows: &[DynamicDnsEntry],
) -> Result<Value> {
    let owned = owned_by(rows, &acc.id, &acc.username, &acc.created_at);
    let zones: Vec<Value> = store
        .list_zones(Some(&acc.id))?
        .into_iter()
        .map(|z| json!({ "name": z.name }))
        .collect();
    Ok(json!({
        "context": { "accountId": acc.id },
        "revision": revision(&owned),
        "entries": owned.iter().map(|e| public_entry(e)).collect::<Vec<_>>(),
        "zones": zones,
        "limit": LIMIT,
    }))
}

/// `GET /api/account/dynamic-dns` (`DynamicDnsResponse`).
pub(crate) fn view(store: &StateStore, account_id: &str) -> Result<Value> {
    let acc = account(store, account_id)?;
    view_of(store, &acc, &dynamic_dns::read(store)?)
}

/// Exactly the named fields and a 64-hex `expectedRevision`.
fn exact_body<'a>(params: &'a Value, keys: &[&str]) -> Result<&'a Map<String, Value>> {
    let body = params
        .get("body")
        .and_then(Value::as_object)
        .filter(|o| o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k)))
        .filter(|o| {
            o["expectedRevision"]
                .as_str()
                .is_some_and(|r| r.len() == 64 && r.bytes().all(|b| b.is_ascii_hexdigit()))
        });
    body.ok_or_else(|| {
        unchanged(
            ErrorCode::Validation,
            "a current revision and the exact dynamic DNS fields are required",
        )
    })
}

/// `dynamic_dns.create`, `.rotate` and `.delete`, serialized by the state writer lease so the
/// agent's `/nic/update` bookkeeping and these changes never overwrite each other.
pub(crate) fn change(
    store: &StateStore,
    caller: &CallerContext,
    op: &str,
    params: &Value,
) -> Result<Value> {
    let account_id = params
        .get("accountId")
        .and_then(Value::as_str)
        .ok_or_else(|| unchanged(ErrorCode::Validation, "accountId is required"))?;
    let id = params.get("id").and_then(Value::as_str);
    let body = if op == "dynamic_dns.create" {
        exact_body(
            params,
            &[
                "description",
                "expectedRevision",
                "hostname",
                "type",
                "zone",
            ],
        )?
    } else {
        exact_body(params, &["expectedRevision"])?
    };
    let mut lease = store.acquire_writer_lease()?;
    let acc = account(store, account_id)?;
    let rows = dynamic_dns::read(store)?;
    let owned: Vec<DynamicDnsEntry> = owned_by(&rows, &acc.id, &acc.username, &acc.created_at)
        .into_iter()
        .cloned()
        .collect();
    if revision(&owned.iter().collect::<Vec<_>>())
        != body["expectedRevision"].as_str().unwrap_or("")
    {
        return Err(unchanged(
            ErrorCode::Conflict,
            "dynamic DNS changed; reload before retrying",
        ));
    }
    let now = now_iso_utc();
    let mut issued = None;
    let next: Vec<DynamicDnsEntry> = match (op, id) {
        ("dynamic_dns.create", None) => {
            let (Some(zone_name), Some(hostname), Some(rtype), Some(text)) = (
                body["zone"].as_str(),
                body["hostname"].as_str(),
                body["type"].as_str(),
                body["description"].as_str(),
            ) else {
                return Err(unchanged(
                    ErrorCode::Validation,
                    "zone, hostname, type and description are text",
                ));
            };
            if !is_hostname(zone_name) || !is_hostname(hostname) || !matches!(rtype, "A" | "AAAA") {
                return Err(unchanged(
                    ErrorCode::Validation,
                    "zone and hostname must be lowercase full DNS names; type must be A or AAAA",
                ));
            }
            let text = dynamic_dns::description(text).map_err(|e| unchanged(e.code, &e.message))?;
            if owned.len() >= LIMIT {
                return Err(unchanged(
                    ErrorCode::LimitExceeded,
                    "dynamic DNS capacity reached",
                ));
            }
            let zone = store
                .get_zone(zone_name)?
                .filter(|z| z.account_id.as_deref() == Some(acc.id.as_str()))
                .filter(|z| hostname == z.name || hostname.ends_with(&format!(".{}", z.name)))
                .ok_or_else(|| {
                    unchanged(
                        ErrorCode::NotFound,
                        "select an owned DNS zone and a hostname inside it",
                    )
                })?;
            if rows
                .iter()
                .any(|e| e.hostname == hostname && e.record_type == rtype)
            {
                return Err(unchanged(
                    ErrorCode::Conflict,
                    "this hostname and record type already have a dynamic DNS credential",
                ));
            }
            let found = matching_records(&zone, hostname, rtype);
            if found.len() > 1 || has_cname(&zone, hostname) {
                return Err(unchanged(
                    ErrorCode::Conflict,
                    "choose a hostname without a CNAME or multiple address records",
                ));
            }
            let secret = random_b64(32);
            let entry = DynamicDnsEntry {
                id: format!("ddns_{}", random_b64(16)),
                account_id: acc.id.clone(),
                account_username: acc.username.clone(),
                account_created_at: acc.created_at.clone(),
                principal_id: caller.principal_id().to_owned(),
                zone: zone.name.clone(),
                zone_id: zone.id.clone(),
                hostname: hostname.to_owned(),
                record_type: rtype.to_owned(),
                record_id: found
                    .first()
                    .map_or_else(|| uuid::Uuid::new_v4().to_string(), |r| r.id.clone()),
                description: text,
                secret_hash: sha256_hex(&secret),
                created_at: now.clone(),
                updated_at: now,
                last_changed_at: None,
                pending_ip: None,
            };
            issued = Some(json!({ "id": entry.id, "secret": secret }));
            rows.iter().cloned().chain([entry]).collect()
        }
        (_, Some(id)) if owned.iter().any(|e| e.id == id) => {
            if op == "dynamic_dns.rotate" {
                let secret = random_b64(32);
                issued = Some(json!({ "id": id, "secret": secret }));
                let hash = sha256_hex(&secret);
                rows.iter()
                    .cloned()
                    .map(|mut e| {
                        if e.id == id {
                            e.secret_hash = hash.clone();
                            e.updated_at = now.clone();
                        }
                        e
                    })
                    .collect()
            } else {
                rows.iter().filter(|e| e.id != id).cloned().collect()
            }
        }
        _ => {
            return Err(unchanged(
                ErrorCode::NotFound,
                "dynamic DNS credential not found",
            ));
        }
    };
    dynamic_dns::write(store, &mut lease, next.clone())?;
    drop(lease);
    let mut out = view_of(store, &acc, &next)?;
    if let (Some(obj), Some(issued)) = (out.as_object_mut(), issued) {
        obj.insert("issued".to_owned(), issued);
    }
    Ok(out)
}
